#!/usr/bin/env python3
"""Real-corpus probe in REPORT mode (bd-reality-core-convergence-1azkt.63).

Drives an `ee` binary black-box through trust -> import -> retrieve -> pack ->
learn on the real-shape CASS corpus (.43) and computes the §16.5 outcome
metrics. Report mode never fails on a metric value; it exits non-zero only on
harness errors (corpus shape precheck, cass provisioning, import crash,
malformed JSON).

    probe.py --ee target/debug/ee [--target-records N] [--out DIR] [--queries all|evaluation]
    probe.py --ee /path/to/ee --real-cass /path/to/cass --cass-sha256 HEX --enforce --out /tmp/ee-report
    probe.py --self-test [--ee target/debug/ee]

Add --qualify-retention to measure 200 publications after the retrieval and
learning checks. The probe looks up writes 1, 100 and 200 by lexical search
and checks the index inventory again. Per-write logical bytes count each file
path, including shared segments. They do not estimate reclaimable space. The isolated run holds no
reader lease across writes and grants no retention exemptions.
A single run records three raw write timings at one scale.
For write-cost scaling, retain real CASS runs with --keep --target-records
1000 and 50000. Supply both summary.json paths to --wcs-runs on the matching
5000 run. Use --enforce-latency for the first and repeated pack and the
CLI calls used by the managed hooks. The hook lesson is added only after
grading and recovery. Cold means first call for that surface, warm is an
immediate repeat in another process. Filesystem caches are left intact.
If pack latency fails, the probe checks the same workspace for a stale
model verification receipt after timing. It never refreshes the cache.

For model comparisons, use --queries evaluation --expect-fast-model-id ID.
The index must identify that local neural model before and after the queries.
Pair the same seed and query IDs across runs. The report retains fresh-process
timings, the ten ranked label sets, reciprocal rank and discounted gain. An
index check does not prove which search tier supplied each individual hit.

Writes ``ee.real_corpus_probe.v2`` JSON to stdout (and DIR/summary.json), plus
one ``ee.test_event.v1`` line per step on stderr. A metric whose surface is
missing reports {"status": "unavailable", "reason": ...}; never zero.

FAIL-CLOSED (bd-reality-core-convergence-1azkt.67). Report mode never fails on a
metric VALUE, but a value indistinguishable from "the harness never ran" is not a
measurement. Three defects made this probe constant-red on macOS while reporting
numbers that read exactly like product failure -- recall 0.0 and UTR null against
a binary that, measured by hand on the same corpus, returned 10 results per query
and UTR 1.0000:

  (a) tempfile.mkdtemp() yields /var/folders/... on macOS, and /var is a symlink,
      so ee's CASS path safety correctly refuses the emulator and the probe dies
      at the import step. Fixed by allocate_physical_root(), which transliterates
      the trusted-target-root resolution in tests/no_mocks_e2e.rs rather than
      deriving a second symlink policy.
  (b) harness errors reported proc.stderr, but ee writes ee.error.v2 envelopes to
      STDOUT, so every message was "... failed (5): " with no reason. Fixed by
      describe_envelope(), which is now the only way this file reports a failure.
  (c) the model passthrough exported EE_MODEL_DIR, which is not in
      src/config/env_registry.rs. The registered name is EE_EMBED_MODEL_DIR; it is
      MODEL_DIR_ENV below and --self-test cross-checks it against the registry.

So a measured zero on a corpus that must not be empty now exits non-zero as a
harness error (zero_guard) carrying the degraded codes that caused it, and
--self-test proves both directions of that guard plus (a), (b) and (c).
"""

from __future__ import annotations

import argparse
import bisect
import collections
import concurrent.futures
import datetime
import functools
import hashlib
import hmac
import html
import importlib
import json
import math
import os
import pathlib
import random
import re
import shutil
import subprocess
import sys
import tempfile
import time

HERE = os.path.dirname(os.path.abspath(__file__))
REPO_ROOT = os.path.dirname(os.path.dirname(HERE))
sys.path.insert(0, HERE)
sys.path.insert(1, os.path.dirname(HERE))
import generate  # noqa: E402
from agent_consume_pack import item_identity  # noqa: E402

# The registered name in src/config/env_registry.rs. EE_MODEL_DIR -- what this
# probe used to export -- appears zero times there and zero times in
# docs/env_vars.md, so it configured nothing. --self-test asserts this constant
# against the registry so a rename cannot re-orphan it.
MODEL_DIR_ENV = "EE_EMBED_MODEL_DIR"
DOWNLOAD_ENV = "EE_EMBED_DOWNLOAD"
ENV_REGISTRY = os.path.join(REPO_ROOT, "src", "config", "env_registry.rs")

SCAFFOLD_PATTERNS = [
    re.compile(r'"[A-Za-z_][A-Za-z0-9_]*"\s*:'),  # JSON keys
    re.compile(r"\b[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}\b"),  # uuids
    re.compile(r"\b(?:msg|req|toolu)_[0-9A-Za-z]{10,}\b"),  # message / request / tool ids
    re.compile(r"\\[nt\"\\]"),  # JSON escapes
    re.compile(r"[{}\[\]]"),
]


def event(step, **fields):
    sys.stderr.write(json.dumps({"schema": "ee.test_event.v1", "suite": "real_corpus_probe",
                                 "step": step, **fields}) + "\n")


class Harness(Exception):
    """A harness failure, optionally carrying a stable machine-readable code.

    `.63` names a code for one specific provisioning failure, so the code
    travels on the exception and lands in the summary as `harness_error_code`.
    It is a SEPARATE field from the prose in `harness_error`: a consumer that
    substring-matches a message is reading a channel that changes whenever the
    wording is improved.
    """

    def __init__(self, message, code=None):
        super().__init__(message)
        self.code = code


# `.63` acceptance: "a missing cass binary yields real_corpus_cass_unavailable".
CASS_UNAVAILABLE = "real_corpus_cass_unavailable"


def assert_no_symlink_component(path, label):
    """Raise if any component of `path` is a symlink.

    ee's CASS path safety refuses an import binary whose path holds a symlink
    component, so the probe must live on a physical path. This mirrors
    `unique_log_dir_at` in tests/no_mocks_e2e.rs, which resolves the trusted
    target root with `canonicalize()` for the same reason (plan Part III sec A,
    2026-09-01); the policy is transliterated here, not re-derived, because the
    repo already carries symlink-workspace policy in several vocabularies
    (bd-68yht) and must not grow another.
    """
    current = os.sep
    for part in [component for component in os.path.abspath(path).split(os.sep) if component]:
        current = os.path.join(current, part)
        if os.path.islink(current):
            raise Harness(
                f"{label} {path!r} contains symlink component {current!r}; ee's CASS path "
                "safety refuses it. Resolve the root to its physical path before use."
            )


def allocate_physical_root(prefix="ee-real-corpus-"):
    """Allocate a scratch root guaranteed free of symlink components.

    On macOS `tempfile.mkdtemp()` returns /var/folders/..., and /var is a symlink
    to /private/var -- which is exactly the refusal that killed every run of this
    probe on the developer's own platform.
    """
    root = os.path.realpath(tempfile.mkdtemp(prefix=prefix))
    assert_no_symlink_component(root, "probe root")
    return root


def success_data(payload):
    """Degraded successes are valid. An error envelope can never also supply evidence."""
    if (isinstance(payload, dict) and payload.get("success") is True
            and "error" not in payload and isinstance(payload.get("data"), dict)):
        return payload["data"]
    return None


def describe_envelope(payload, err):
    """Render an ee failure the way ee actually reports one.

    ee writes ee.error.v2 envelopes to STDOUT, so a harness that quotes stderr
    quotes the empty string. Every failure message in this file goes through
    here so that defect cannot silently return.
    """
    parts = []
    if payload is None:
        parts.append("no JSON on stdout")
    elif isinstance(payload, dict):
        if payload.get("success") is True and "error" in payload:
            return "contradictory success and error fields"
        error = payload.get("error")
        if isinstance(error, dict):
            for field in ("code", "message", "repair"):
                value = error.get(field)
                if value:
                    parts.append(f"{field}={value}")
        codes = sorted(degraded_codes(payload.get("degraded") or []))
        if codes:
            parts.append("degraded=" + ",".join(codes))
        if not parts:
            parts.append("stdout envelope carried no error block: " + json.dumps(payload)[:300])
    else:
        parts.append("stdout envelope was not an object: " + json.dumps(payload)[:200])
    tail = (err or "").strip()
    if tail:
        parts.append("stderr=" + tail[-300:])
    return "; ".join(parts)


# Metrics whose zero is indistinguishable from a dead harness. Each entry is
# (dotted path into summary["metrics"], human label).
#
# recall_at_5 is DELIBERATELY NOT HERE, and the reason is measured. The oracle
# reaches scale by seeding copies of each judged scenario while judgments label
# only the authored core, so at scale a correct answer is usually a seeded copy
# rather than the original span itself. Original-only recall@5 fell from
# 0.4583 at 502 records to 0.0375 at 4009 and to 0.0 at 12009 while
# scenario_hit_at_5 stayed high. Scenario hits alone cannot establish
# coverage of the required concepts.
# Guarding on it made this guard fire on legitimate scale behaviour -- the
# "constant-red is the same defect as constant-green" failure it exists to
# prevent, reintroduced one level up.
#
# scenario_hit_at_5 is the scale-invariant form of the same question (did the
# top 5 include a span from a judged scenario, copy or original), so it is the
# correct sentinel: it can only be zero if retrieval genuinely returned nothing
# relevant, which is the condition worth failing closed on.
ZERO_GUARDED = [
    ("scenario_hit_at_5.value", "scenario_hit_at_5"),
    ("FAR.packed_items", "packed items"),
    ("UTR.value", "UTR"),
]


def zero_guard(metrics, per_query, total_records, query_count):
    """Return a harness-error string when a measured value cannot be a measurement.

    Report mode must not publish a 0.0 that is indistinguishable from "the probe
    never retrieved anything", because that is precisely what made this gate
    constant-red for three weeks while reading as a product failure. The returned
    message names the degraded codes observed across the run, which is the
    diagnostic that was missing: `index_incompatible` in every per-query entry is
    a product finding, and an empty corpus is a harness finding, and before this
    guard existed they produced byte-identical output.
    """
    if not total_records or not query_count:
        return (
            f"empty world: corpus holds {total_records} records and {query_count} judged "
            "queries, so no metric computed from it is a measurement"
        )
    observed = sorted({code for row in per_query for code in row.get("pack_degraded", [])})
    for path, label in ZERO_GUARDED:
        key, field = path.split(".")
        value = (metrics.get(key) or {}).get(field)
        if value is None or value == 0:
            return (
                f"{label} measured {value!r} on a corpus of {total_records} records and "
                f"{query_count} judged queries, which must not be empty; publishing it as a "
                "metric would make a harness failure indistinguishable from a product failure. "
                + (f"degraded codes observed: {', '.join(observed)}" if observed
                   else "no degraded codes were reported, so look at the harness first")
            )
    return None


def surface_or_unavailable(payload, *names, surface):
    """First present value, or an `unavailable` record that says why.

    `.63` acceptance: "a metric whose prerequisite surface does not exist yet
    reports `unavailable` with a reason; it never reports zero." A bare `null`
    satisfies the never-zero half and fails the other one -- it cannot be told
    apart from "the surface answered and the answer was empty". The baseline
    recorded on that bead published `admission: null` for v0.16.0, a release
    where the surface genuinely did not exist, and nothing in the output said so.

    `zero_guard` cannot cover these: it walks `metrics`, and these fields live in
    `summary["import"]`.

    The presence test is `is not None`, not truthiness. The chain this replaced
    used `or`, so a genuine zero -- zero spans imported, zero admitted -- fell
    through to the next spelling and then to None, turning a real measurement
    into an absent surface. That is the inverse of the defect this file exists
    to prevent, so --self-test asserts a zero survives.
    """
    for name in names:
        value = find_key(payload, name)
        if value is not None:
            return value
    return {"status": "unavailable",
            "reason": f"{surface} absent from this ee's import response; looked for "
                      + ", ".join(names)}


def model_env(model_cache, download=None):
    """The embedding passthrough, as a dict so --self-test can assert the exported
    NAMES behaviourally instead of grepping this file for a string.

    The probe strips every EE_* variable from its child environment on purpose, so
    these two are the only route for an operator to say which embedder to measure.
    Both names are registered in src/config/env_registry.rs and --self-test asserts
    that; the probe's own knobs stay EE_PROBE_*-prefixed so they cannot be confused
    with product configuration.

    Nothing is defaulted here. The probe measures whatever ee does with no
    embedding configuration unless told otherwise, because the DEFAULT policy is
    the one users get and the one that was silently broken.
    """
    env = {}
    if model_cache:
        env[MODEL_DIR_ENV] = model_cache
    if download:
        env[DOWNLOAD_ENV] = download
    return env


def registered_env_names(path=None):
    """Every `"EE_*"` string literal in src/config/env_registry.rs."""
    with open(path or ENV_REGISTRY, encoding="utf-8") as registry:
        source = registry.read()
    return set(re.findall(r'"(EE_[A-Z0-9_]+)"', source))


def read_to_string(rel_path):
    """Read a repo-relative file as UTF-8 text (tracked by check-golden-consumption.py)."""
    path = os.path.join(REPO_ROOT, rel_path)
    with open(path, encoding="utf-8") as handle:
        return handle.read()


def fail_closed_contract_snapshot():
    """Produce the canonical fail-closed contract pinned by tests/golden/probe-fail-closed.snap."""
    healthy = {
        "scenario_hit_at_5": {"value": 0.925},
        "recall_at_5": {"mean": 0.0375},
        "FAR": {"packed_items": 29},
        "UTR": {"value": 1.0},
    }
    return {
        "schema": "ee.real_corpus_probe.fail_closed_contract.v1",
        "bead": "bd-reality-core-convergence-1azkt.67",
        "registered_env_vars": {
            "model_dir": MODEL_DIR_ENV,
            "download": DOWNLOAD_ENV,
            "model_env_both": model_env("/m", "off"),
            "model_env_none": model_env(None),
        },
        "zero_guarded_metrics": [
            {"path": path, "label": label} for path, label in ZERO_GUARDED
        ],
        "zero_guard_cases": {
            "healthy": zero_guard(healthy, [], 4009, 40),
            "scale_recall_zero_allowed": zero_guard(
                dict(healthy, recall_at_5={"mean": 0.0}), [], 12009, 20
            ),
            "scenario_hit_zero_with_degraded": zero_guard(
                dict(healthy, scenario_hit_at_5={"value": 0.0}),
                [{"pack_degraded": ["index_incompatible"]}],
                4009,
                40,
            ),
            "packed_items_zero_without_degraded": zero_guard(
                dict(healthy, FAR={"packed_items": 0}), [], 4009, 40
            ),
            "utr_null_without_degraded": zero_guard(
                dict(healthy, UTR={"value": None}), [], 4009, 40
            ),
            "empty_corpus": zero_guard(healthy, [], 0, 40),
            "zero_judged_queries": zero_guard(healthy, [], 4009, 0),
        },
        "describe_envelope_cases": {
            "error_envelope_with_degraded": describe_envelope(
                {
                    "error": {
                        "code": "index_incompatible",
                        "message": "index generation does not match schema",
                        "repair": "run `ee index rebuild`",
                    },
                    "degraded": [{"code": "lexical_only_fallback"}],
                },
                "",
            ),
            "no_json_stdout": describe_envelope(None, ""),
            "no_json_stdout_with_stderr": describe_envelope(None, "fatal panic\n"),
        },
        "absent_surface_cases": {
            "present": surface_or_unavailable(
                {"data": {"evidenceAdmission": {"admitted": 988, "quarantined": 3021}}},
                "evidence_admission",
                "evidenceAdmission",
                surface="evidence admission",
            ),
            "absent": surface_or_unavailable(
                {"data": {"spansImported": 7}},
                "evidence_admission",
                "evidenceAdmission",
                surface="evidence admission",
            ),
            "zero_preserved": surface_or_unavailable(
                {"data": {"spansImported": 0}},
                "spans_imported",
                "spansImported",
                surface="imported-span count",
            ),
        },
        "provisioning_refusal_code": CASS_UNAVAILABLE,
    }


def strict_json(raw):
    """Reject ambiguous evidence before reserialization can hide duplicate fields."""
    def unique(pairs):
        obj = dict(pairs)
        if len(obj) != len(pairs):
            raise ValueError("duplicate observation field")
        return obj

    def finite(token):
        value = float(token)
        if not math.isfinite(value):
            raise ValueError("nonfinite observation")
        return value

    try:
        return json.loads(raw, object_pairs_hook=unique, parse_float=finite, parse_constant=finite)
    except RecursionError as exc:
        raise ValueError("excessive observation nesting") from exc


def parse_observation(raw, *, command=None):
    try:
        return strict_json(raw)
    except ValueError as exc:
        if command is not None:
            raise Harness(f"malformed JSON from ee {command}", "ee_invalid_json") from None
        raise Harness("invalid measurement JSON") from exc


def run_ee(ee, args, env, cwd, timeout=900, *, capture=None, capture_path=None):
    started = time.monotonic()
    try:
        proc = subprocess.run([ee, *args], env=env, cwd=cwd, capture_output=True, text=True, timeout=timeout)
    except subprocess.TimeoutExpired:
        raise Harness(f"ee {args[0]} exceeded {timeout}s", "ee_timeout") from None
    except (OSError, UnicodeError):
        raise Harness(f"could not run or decode ee {args[0]}", "ee_io_error") from None
    elapsed = time.monotonic() - started
    if capture is not None:
        raw = proc.stdout.encode("utf-8")
        if capture_path is not None:
            with open(capture_path, "xb") as stream:
                stream.write(raw)
        capture.update(exit=proc.returncode, seconds=elapsed, bytes=len(raw),
                       sha256=hashlib.sha256(raw).hexdigest())
    payload = parse_observation(proc.stdout, command=args[0]) if proc.stdout.strip() else None
    return proc.returncode, payload, elapsed, proc.stderr


def install_cass_fixture(root):
    """ee only runs an import binary literally named `cass` from a directory
    nobody else can write, so the emulator is installed as one.

    A missing emulator source is a PROVISIONING failure, not a defect in this
    file, and it gets the code `.63` names for it. Without the pre-check,
    `shutil.copyfile` raises a bare FileNotFoundError traceback, which reads as
    a probe bug and sends the reader to the wrong place entirely.
    """
    source = os.path.join(HERE, "cass_fixture.py")
    if not os.path.isfile(source):
        raise Harness(
            f"cass emulator source {source!r} is missing, so no import binary can be "
            "provisioned and nothing that needs cass is measurable. This is a "
            "provisioning gap, not a product result.",
            code=CASS_UNAVAILABLE,
        )
    bin_dir = os.path.join(root, "bin")
    os.makedirs(bin_dir, exist_ok=True)
    os.chmod(bin_dir, 0o755)
    target = os.path.join(bin_dir, "cass")
    shutil.copyfile(source, target)
    os.chmod(target, 0o555)
    # The exact path ee's trust check inspects, so assert the policy here too
    # rather than trusting that the root was allocated correctly upstream.
    assert_no_symlink_component(target, "cass emulator path")
    if not os.access(target, os.X_OK):
        raise Harness(
            f"cass emulator {target!r} installed but is not executable, so ee's import "
            "would fail later with an error that names ee rather than this harness.",
            code=CASS_UNAVAILABLE,
        )
    return target


def file_sha256(path):
    digest = hashlib.sha256()
    with open(path, "rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def provision_real_cass(binary, expected_digest, corpus, root, workspace, env, manifest):
    """Index a private copy and read the session inventory from that same CASS."""
    binary = os.path.abspath(binary)
    if (os.path.basename(binary) != "cass" or not os.path.isfile(binary)
            or not os.access(binary, os.X_OK)):
        raise Harness(f"--real-cass requires an executable named cass: {binary!r}",
                      code=CASS_UNAVAILABLE)
    assert_no_symlink_component(binary, "real cass binary")
    env["EE_CASS_BINARY"] = binary
    env["CASS_DATA_DIR"] = os.path.join(root, "cass-data")
    env["CASS_IGNORE_SOURCES_CONFIG"] = "1"
    try:
        digest = file_sha256(binary)
        if digest != expected_digest:
            raise Harness("real CASS executable does not match --cass-sha256", code=CASS_UNAVAILABLE)
        index = subprocess.run(
            [os.path.join(HERE, "index_with_real_cass.sh"), "--cass", binary,
             "--sha256", expected_digest, "--corpus", corpus, "--data-dir", root],
            cwd=workspace, env=env, capture_output=True, text=True, timeout=7200)
        if index.returncode:
            raise Harness(f"real CASS index failed ({index.returncode}): {index.stderr[-1500:]}",
                          code=CASS_UNAVAILABLE)
        receipt = strict_json(index.stdout)
        if (not isinstance(receipt, dict) or receipt.get("schema") != "ee.real_shape_cass.real_index.v1"
                or receipt.get("data_dir") != root or receipt.get("corpus") != corpus
                or receipt.get("conversations") != len(manifest["sessions"])
                or receipt.get("indexer") != "real"
                or receipt.get("binary_sha256") != expected_digest
                or receipt.get("path_policy") != "basename_cass_no_symlink"
                or receipt.get("version_drift") is not False):
            raise Harness("real CASS index receipt does not match the generated corpus")
        listing = subprocess.run(
            [binary, "sessions", "--workspace", workspace, "--json",
             "--limit", str(len(manifest["sessions"]) + 1), "--data-dir", env["CASS_DATA_DIR"]],
            cwd=workspace, env=env, capture_output=True, text=True, timeout=900)
        if listing.returncode:
            raise Harness(f"real CASS session listing failed ({listing.returncode}): "
                          f"{listing.stderr[-1500:]}", code=CASS_UNAVAILABLE)
        counts = indexed_session_counts(strict_json(listing.stdout), root, manifest)
        receipt["binary_sha256"] = digest
        return receipt, counts
    except (OSError, subprocess.TimeoutExpired, ValueError) as error:
        raise Harness(f"real CASS provisioning failed: {error}", code=CASS_UNAVAILABLE) from error


def indexed_session_counts(listing, root, manifest):
    # JSONL contains metadata and tool records. The number of messages CASS
    # discovers can differ from the number of physical lines used to grade spans.
    expected = {os.path.join(root, row["path"]): row["path"] for row in manifest["sessions"]}
    counts = {}
    sessions = listing.get("sessions") if isinstance(listing, dict) else None
    if not isinstance(sessions, list):
        identity_error("real CASS did not return a session inventory")
    for row in sessions:
        if not isinstance(row, dict):
            identity_error("invalid real CASS session row")
        path = row.get("path", row.get("source_path"))
        count = row.get("message_count")
        if (not isinstance(path, str) or path not in expected or expected[path] in counts
                or type(count) is not int or count <= 0):
            identity_error("unknown, duplicate or invalid real CASS session")
        counts[expected[path]] = count
    if len(counts) != len(expected):
        identity_error("real CASS did not index every generated session")
    return counts


def walk(value):
    yield value
    if isinstance(value, dict):
        for v in value.values():
            yield from walk(v)
    elif isinstance(value, list):
        for v in value:
            yield from walk(v)


def find_key(value, key):
    for node in walk(value):
        if isinstance(node, dict) and key in node:
            return node[key]
    return None


CASS_LOCATOR_RE = re.compile(
    r"cass-session://(sess_[0-7][0-9A-HJKMNP-TV-Z]{25})#L([1-9][0-9]*)-([1-9][0-9]*)"
)
IDENTITY_ERROR = "real_corpus_identity_invalid"


def identity_error(message):
    raise Harness(message, code=IDENTITY_ERROR)


def inspection_rows(payload, table, count, workspace):
    """Accept only complete reads from the database that owns this corpus."""
    data = success_data(payload)
    if data is None or payload.get("schema") != "ee.response.v2" or data.get("command") != "db inspect":
        identity_error(f"missing {table} inspection response")
    report = data.get("report")
    if (not isinstance(report, dict)
            or report.get("databasePath") != str(pathlib.Path(workspace) / ".ee" / "ee.db")):
        identity_error(f"{table} inspection does not identify the corpus database")
    rows = report.get("rows")
    if (type(count) is not int or count <= 0 or report.get("table") != table
            or report.get("exists") is not True or report.get("error") is not None
            or not isinstance(rows, list) or len(rows) != count
            or type(report.get("tableRowCount")) is not int
            or type(report.get("returnedRowCount")) is not int
            or report["tableRowCount"] != count or report["returnedRowCount"] != count
            or any(not isinstance(row, dict) or not isinstance(row.get("values"), dict)
                   for row in rows)):
        identity_error(f"incomplete or invalid {table} inspection; expected exactly {count} rows")
    return [row["values"] for row in rows]


def join_imported_sessions(manifest, corpus, imported, inspected, workspace_id, indexed_counts=None):
    """Join exact persisted source identities, never response/discovery order.

    The import report deliberately redacts sourcePath. Read-only db inspection
    supplies the stored cass_session_id and source_path; both must name the same
    generated file. The report's session ID set is then cross-checked.
    """
    counts = (indexed_counts if indexed_counts is not None else
              {s["path"]: s["message_count"] for s in manifest["sessions"]})
    expected = {}
    for source in manifest["sessions"]:
        path = os.path.join(os.path.realpath(corpus), source["path"])
        if path in expected:
            identity_error("duplicate source path in corpus manifest")
        expected[path] = source
    rows = inspection_rows(inspected, "sessions", len(expected), manifest["workspace"])
    path_by_session = {}
    mapped_paths = set()
    for row in rows:
        sid = row.get("id")
        source_path = row.get("cass_session_id")
        source = expected.get(source_path) if isinstance(source_path, str) else None
        if (not isinstance(sid, str) or not sid.startswith("sess_")
                or sid in path_by_session or source is None or source_path in mapped_paths
                or row.get("source_path") != source_path
                or row.get("workspace_id") != workspace_id
                or type(row.get("message_count")) is not int
                or row["message_count"] != counts[source["path"]]):
            identity_error("missing, duplicate or conflicting persisted CASS session identity")
        path_by_session[sid] = source["path"]
        mapped_paths.add(source_path)
    sessions_out = (success_data(imported) or {}).get("sessions")
    if not isinstance(sessions_out, list) or len(sessions_out) != len(expected):
        identity_error("import response does not cover every corpus session")
    seen = set()
    for row in sessions_out:
        if not isinstance(row, dict):
            identity_error("import session result is not an object")
        sid = row.get("sessionId")
        if (not isinstance(sid, str) or sid not in path_by_session or sid in seen
                or row.get("status") not in ("imported", "skipped")
                or type(row.get("messageCount")) is not int
                or row["messageCount"] != counts[path_by_session[sid]]):
            identity_error("import response conflicts with persisted session identities")
        seen.add(sid)
    if seen != set(path_by_session):
        identity_error("import response omitted a persisted session identity")
    return path_by_session


def locate(node, path_by_session, record_counts):
    """Resolve evidence using only typed session/line fields and canonical URIs.

    Query text, excerpts, notes and search-document URIs are not identity evidence.
    Ask's span.byteStart/byteEnd are content offsets, not transcript line numbers.
    All supplied witnesses must agree, including when one is incomplete.
    """
    if not isinstance(node, dict):
        identity_error("retrieval item is not an object")
    metadata = node.get("metadata", {})
    if not isinstance(metadata, dict):
        identity_error("retrieval metadata is not an object")
    evidence = (node.get("entityKind") == "evidence_span"
                or metadata.get("entity_kind") == "evidence_span"
                or metadata.get("kind") == "evidence_span"
                or str(node.get("docId", "")).startswith("ev_")
                or node.get("evidenceSpanId") is not None
                or node.get("evidenceId") is not None)
    if not evidence:
        return None
    witnesses = {"session": set(), "start": set(), "end": set()}
    for fields in (node, metadata):
        for kind, names in (("session", ("sessionId", "session_id")),
                            ("start", ("startLine", "start_line")),
                            ("end", ("endLine", "end_line"))):
            for name in names:
                value = fields.get(name)
                if value is None:
                    continue
                if kind == "session":
                    if not isinstance(value, str) or not value:
                        identity_error("invalid typed evidence session ID")
                else:
                    if isinstance(value, str) and re.fullmatch(r"[1-9][0-9]*", value):
                        value = int(value)
                    if type(value) is not int or value < 1:
                        identity_error("invalid typed evidence line number")
                witnesses[kind].add(value)
    uris = [node.get("provenanceUri"), metadata.get("provenance_uri")]
    provenance = node.get("provenance", [])
    if not isinstance(provenance, list) or any(not isinstance(p, dict) for p in provenance):
        identity_error("invalid evidence provenance list")
    uris.extend(p.get("uri") for p in provenance)
    for uri in uris:
        if uri is None:
            continue
        if not isinstance(uri, str):
            identity_error("invalid evidence provenance URI")
        if not uri.startswith("cass-session:"):
            continue
        match = CASS_LOCATOR_RE.fullmatch(uri)
        if match is None:
            identity_error("malformed canonical CASS evidence URI")
        sid, start, end = match.groups()
        witnesses["session"].add(sid)
        witnesses["start"].add(int(start))
        witnesses["end"].add(int(end))
    if any(len(values) != 1 for values in witnesses.values()):
        identity_error("missing or conflicting evidence session/line provenance")
    sid = next(iter(witnesses["session"]))
    start = next(iter(witnesses["start"]))
    end = next(iter(witnesses["end"]))
    path = path_by_session.get(sid)
    if path is None or path not in record_counts or not 1 <= start <= end <= record_counts[path]:
        identity_error("evidence locator names an unknown session or invalid transcript range")
    return path, start, end


def label_index(label_instances):
    """Index exact concept locations once; range lookups need no corpus scan."""
    by_path = {}
    for label, instances in label_instances.items():
        for where in instances:
            by_path.setdefault(where["path"], []).append((where["line"], label))
    return {path: sorted(rows) for path, rows in by_path.items()}


def labels_hit(loc, indexed):
    if loc is None:
        return set()
    path, start, end = loc
    rows = indexed.get(path, [])
    first = bisect.bisect_left(rows, (start, ""))
    labels = set()
    for index in range(first, len(rows)):
        line, label = rows[index]
        if line > end:
            break
        labels.add(label)
    return labels


RETRIEVAL_DIGEST = "6f36e084194a54bab0c980f4ea67871b0c736adddf16d16c33f71efa6aade190"
REPLICATION_INCIDENTS = frozenset({
    "flaky-timeout-test", "storage-decision", "migration-not-null",
    "codex-pytest-fixture", "rustc-borrow-error",
})
SUPPLY_UNKNOWN = "real_corpus_insufficient_evidence"


def evidence_policy(row):
    # The inspector returns a JSON string inside its envelope. Parsing the
    # envelope alone does not detect conflicting admission decisions here.
    try:
        policy = strict_json(row.get("metadata_json"))
    except (TypeError, ValueError):
        raise Harness("missing or invalid evidence policy", SUPPLY_UNKNOWN) from None
    if not isinstance(policy, dict):
        raise Harness("invalid evidence policy", SUPPLY_UNKNOWN)
    return policy


def inspect_supply(payload, stored_workspace, path_by_session, record_counts, equivalents, spans):
    """Join the full public inventory before any retrieval, including excluded rows.

    This fixture imports one CASS record per line. Missing rows, partial pages
    and ambiguous identities cannot establish that a concept was unavailable.
    """
    workspace_id = stored_workspace["id"]
    if (type(spans) is not int or spans <= 0 or spans != sum(record_counts.values())
            or not isinstance(workspace_id, str) or not workspace_id
            or any(not re.fullmatch(r"sess_[0-7][0-9A-HJKMNP-TV-Z]{25}", sid)
                   for sid in path_by_session)
            or set(path_by_session.values()) != set(record_counts)
            or len(path_by_session) != len(record_counts)):
        raise Harness("incomplete CASS source coverage", SUPPLY_UNKNOWN)
    try:
        rows = inspection_rows(payload, "evidence_spans", spans, stored_workspace["path"])
    except Harness as error:
        raise Harness(str(error), SUPPLY_UNKNOWN) from None
    inventory, seen = {}, set()
    supply = {"search": set(), "pack": set()}
    for row in rows:
        sid, key = row.get("session_id"), row.get("id")
        start, end = row.get("start_line"), row.get("end_line")
        path = path_by_session.get(sid) if isinstance(sid, str) else None
        if (row.get("workspace_id") != workspace_id or not path
                or not isinstance(key, str) or not re.fullmatch(r"ev_[0-7][0-9A-HJKMNP-TV-Z]{25}", key)
                or key in inventory or type(start) is not int or type(end) is not int
                or not 1 <= start == end <= record_counts[path] or (path, start) in seen):
            raise Harness("missing or conflicting CASS record identity", SUPPLY_UNKNOWN)
        seen.add((path, start))
        policy = evidence_policy(row)
        binding = {"producerKind": row.get("producer_kind"),
                   "securityPolicyEpoch": row.get("security_policy_epoch"),
                   "canonicalProvenanceRevision": row.get("canonical_provenance_revision"),
                   "canonicalExcerptHash": row.get("canonical_excerpt_hash"),
                   "searchEligibility": row.get("search_eligibility"),
                   "packEligibility": row.get("pack_eligibility")}
        if (policy.get("schema") != "ee.evidence.security_metadata.v1"
                or binding["producerKind"] != "cass_import"
                or any(type(v) is not type(policy.get(k)) or v != policy.get(k)
                       for k, v in binding.items())
                or any(type(binding[k]) is not int or not 0 < binding[k] < 2**32
                       for k in ("securityPolicyEpoch", "canonicalProvenanceRevision"))
                or not isinstance(row.get("content_hash"), str)
                or not re.fullmatch(r"blake3:[a-f0-9]{64}", row["content_hash"])
                or binding["canonicalExcerptHash"] != row["content_hash"]):
            raise Harness("unverified evidence policy, hash or revision", SUPPLY_UNKNOWN)
        inventory[key] = dict(binding, sessionId=sid, startLine=start, endLine=end,
                              contentHash=row["content_hash"])
        inventory[key].update(inspected_reader_fields(row, policy))
        for stage in supply:
            decision = binding[stage + "Eligibility"]
            if decision == "admitted":
                supply[stage].update(labels_hit((path, start, end), equivalents))
            elif decision not in ("denied", "quarantined"):
                raise Harness("unknown evidence eligibility", SUPPLY_UNKNOWN)
    return inventory, supply


def inspected_reader_fields(row, policy):
    """Use the same field names as the recovery inventory for screened evidence."""
    if "admitted" not in (row.get("pack_eligibility"), row.get("search_eligibility")):
        return {}
    return dict(excerpt=row.get("excerpt"), spanKind=row.get("span_kind"), role=row.get("role"),
                instructionRisk=row.get("instruction_risk"), screeningVersion=row.get("screening_version"),
                secretRedactionStatus=policy.get("secretRedactionStatus"))


def inventory_metadata(inventory):
    """Keep the inventory digest over identities, policy and content hashes.

    The evidence file has its own byte digest. Its excerpts are used to
    verify returned text, without changing the metadata receipt.
    """
    private = {"excerpt", "spanKind", "role", "instructionRisk", "screeningVersion", "secretRedactionStatus"}
    return {key: {k: v for k, v in row.items() if k not in private} for key, row in inventory.items()}


def concept_outcome(required, admitted, ranks):
    """Count distinct concepts. Repeating a hit costs a slot without adding coverage."""
    eligible = required & admitted
    found, repeats = set(), 0
    for labels in ranks:
        hits = required & labels
        if not hits <= eligible:
            raise Harness("selected evidence has no admitted support", SUPPLY_UNKNOWN)
        repeats += bool(hits and hits <= found)
        found.update(hits)
    return {"eligible": sorted(eligible), "excluded": sorted(required - eligible),
            "covered": sorted(found), "missing": sorted(eligible - found),
            "repeat_slots": repeats, "complete": found == eligible if eligible else None}


def concept_totals(queries):
    """Group by available supply independently for each retrieval surface."""
    totals = {}
    for stage in ("search", "pack", "citation"):
        rows = [q["concepts"][stage] for q in queries]
        groups = {name: {"tasks": 0, "complete": 0} for name in ("single", "multi")}
        counts = collections.Counter()
        for row in rows:
            size = len(row["eligible"])
            for field in ("eligible", "excluded", "covered", "missing"):
                counts[field] += len(row[field])
            counts["repeat_slots"] += row["repeat_slots"]
            if not size:
                counts["no_supply"] += 1
                continue
            group = groups["single" if size == 1 else "multi"]
            group["tasks"] += 1
            group["complete"] += row["complete"]
        totals[stage] = {"no_supply": 0, **counts, **groups}
    return totals


def scaffold_ratio(text):
    if not text:
        return 0.0
    masked = text
    scaffold = 0
    for pattern in SCAFFOLD_PATTERNS:
        for match in pattern.finditer(masked):
            scaffold += len(match.group(0))
        masked = pattern.sub(" ", masked)
    return min(1.0, scaffold / len(text))


def pack_token_counts(data, items, maximum):
    """Conservative useful-token bound using the actual pack budget currency.

    A mixed item gets no credit. A character fraction cannot tell us which
    tokens contain scaffolding, and the CLI does not expose token offsets.
    """
    pack = data["pack"]
    budget = pack.get("budget")
    if not isinstance(budget, dict):
        raise Harness("missing or invalid pack token budget")
    costs = [item.get("estimatedTokens") for item in items]
    used = budget.get("usedTokens")
    if (any(type(cost) is not int or cost <= 0 or type(item.get("tokenCost")) is not int
            or item["tokenCost"] != cost or item.get("feasible") is not True
            for item, cost in zip(items, costs, strict=True))
            or type(used) is not int or not 0 <= used <= maximum or sum(costs) != used
            or type(budget.get("maxTokens")) is not int or budget["maxTokens"] != maximum
            or type(pack["selectionAudit"].get("budgetLimit")) is not int
            or pack["selectionAudit"]["budgetLimit"] != maximum
            or type(pack["selectionAudit"].get("budgetUsed")) is not int
            or pack["selectionAudit"]["budgetUsed"] != used):
        raise Harness("pack item token costs disagree with the observed budget")
    useful = sum(cost for item, cost in zip(items, costs, strict=True) if not scaffold_ratio(item["content"]))
    return useful, used


def token_ratio(useful, total):
    return {"value": useful / total if total else None, "useful_tokens": useful,
            "packed_tokens": total, "encoding": "tiktoken_cl100k_base_or_char4_v1",
            "credit": "scaffold_free_items_lower_bound", "target": ">= 0.95"}


def proposal_texts(data, sid, admitted):
    """Grade only complete proposals backed by the reviewed transcript."""
    rows = data.get("candidates")
    count = data.get("evidenceSpanCount")
    if (data.get("sessionId") != sid or data.get("proposeMode") is not True
            or data.get("sessionProvenanceUri") != f"cass-session://{sid}" or data.get("dryRun") is not False
            or type(count) is not int or count != len(admitted)
            or not isinstance(rows, list) or type(data.get("candidateCount")) is not int
            or len(rows) != data["candidateCount"]):
        raise Harness("incomplete review session candidate inventory")
    seen, topics, texts = set(), set(), []
    for row in rows:
        if (not isinstance(row, dict) or not isinstance(row.get("candidateId"), str)
                or not re.fullmatch(r"curate_[0-7][0-9A-HJKMNP-TV-Z]{25}", row["candidateId"])
                or row["candidateId"] in seen
                or type(row.get("persisted")) is not bool
                or not isinstance(row.get("topicKey"), str) or not row["topicKey"].strip()
                or not isinstance(row.get("proposedContent"), str) or not row["proposedContent"].strip()
                or row.get("contentHash") != excerpt_hash(row["proposedContent"])):
            raise Harness("duplicate or malformed review proposal")
        sources = row.get("sourceIds")
        if (row.get("sourceType") != "agent_inference" or not isinstance(sources, list)
                or not 0 < len(sources) <= count
                or not all(isinstance(key, str) and re.fullmatch(r"ev_[0-7][0-9A-HJKMNP-TV-Z]{25}", key)
                           for key in sources)
                or len(set(sources)) != len(sources)
                or not admitted.issuperset(sources)):
            raise Harness("proposal sources differ from admitted session evidence")
        seen.add(row["candidateId"])
        topics.add(row["topicKey"])
        texts.append(row["proposedContent"])
    if type(data.get("topicCount")) is not int or len(topics) != data["topicCount"]:
        raise Harness("inconsistent review session topic count")
    # A previously proposed candidate can be returned without a new write.
    if data.get("durableMutation") is not any(row["persisted"] for row in rows):
        raise Harness("review mutation differs from persisted candidates")
    return texts


def write_cost_slope(points):
    """Least-squares slope of log median write latency on log actual records."""
    if len(points) != 3:
        raise Harness("write cost requires three scales")
    xs, ys = [], []
    for target, (size, seconds) in zip((1000, 5000, 50000), points, strict=True):
        if (type(size) is not int or not target <= size < target + 100
                or not isinstance(seconds, list) or len(seconds) != 3
                or any(type(t) not in (int, float) or not 0 < t < math.inf for t in seconds)):
            raise Harness("invalid write-cost scale or timing sample")
        xs.append(math.log(size))
        ys.append(math.log(sorted(seconds)[1]))
    x_mean, y_mean = sum(xs) / 3, sum(ys) / 3
    return (sum((x - x_mean) * (y - y_mean) for x, y in zip(xs, ys, strict=True))
            / sum((x - x_mean) ** 2 for x in xs))


def write_workload(index):
    return f"Probe write-cost sample {index}: rotate the staging bucket credentials monthly."


MEMORY_ID_RE = re.compile(r"mem_[0-7][0-9A-HJKMNP-TV-Z]{25}")


def indexed_memory_id(data):
    memory = data.get("memoryId")
    if (data.get("persisted") is not True or data.get("dry_run") is not False
            or data.get("indexStatus") != "indexed" or data.get("index_status") != "indexed"
            or not isinstance(memory, str) or data.get("memory_id") != memory
            or not MEMORY_ID_RE.fullmatch(memory)):
        raise Harness("write did not persist and index a memory")
    return memory


def check_write_receipt(payload, workspace, workspace_id, seen):
    """Bind all write-cost, hook and retention samples to one store and distinct jobs."""
    data = payload["data"]
    memory = indexed_memory_id(data)
    job = data.get("indexJobId")
    if (payload.get("schema") != "ee.response.v2" or data.get("command") != "remember"
            or data.get("database_path") != str(pathlib.Path(workspace) / ".ee" / "ee.db")
            or (workspace_id is not None and data.get("workspace_id") != workspace_id)
            or not isinstance(job, str) or not re.fullmatch(r"sidx_[0-7][0-9A-HJKMNP-TV-Z]{25}", job)
            or data.get("index_job_id") != job or job in seen or memory in seen):
        raise Harness("inconsistent or repeated write receipt for the corpus workspace")
    seen.update((memory, job))


def pack_envelope_ok(payload):
    data = payload["data"]
    pack = data.get("pack")
    return (payload.get("schema") == "ee.response.v2" and data.get("command") == "pack"
            and isinstance(pack, dict) and pack.get("schema") == "ee.pack.v2")


def check_pack_receipt(payload, seconds, seen):
    """Identical selections may share a hash, but each CLI pack has its own ledger row."""
    data = payload["data"]
    ledger = data.get("ledgerPackId")
    pack = data.get("pack")
    slo = pack.get("slo") if isinstance(pack, dict) else None
    actuals = slo.get("actuals") if isinstance(slo, dict) else None
    elapsed_ms = actuals.get("elapsedMs") if isinstance(actuals, dict) else None
    if (not pack_envelope_ok(payload)
            or not isinstance(ledger, str) or not re.fullmatch(r"pack_[0-7][0-9A-HJKMNP-TV-Z]{25}", ledger)
            or ledger in seen):
        raise Harness("missing, invalid or repeated pack ledger receipt")
    # The CLI subtracts setup time from this internal clock. It can be
    # smaller than the full process time, but cannot exceed it.
    if (type(seconds) not in (int, float) or not 0 < seconds < math.inf
            or type(elapsed_ms) is not int or not 0 <= elapsed_ms <= seconds * 1000):
        raise Harness("invalid pack elapsed time or impossible wall time")
    seen.add(ledger)


def check_index_receipt(payload, seconds, workspace):
    """Model checks and hook timings must describe the same local index."""
    data = payload["data"]
    root = pathlib.Path(workspace) / ".ee"
    elapsed = data.get("elapsedMs")
    if (payload.get("schema") != "ee.response.v2" or data.get("command") != "index_status"
            or data.get("databasePath") != str(root / "ee.db") or data.get("indexDir") != str(root / "index")
            or type(elapsed) not in (int, float) or not 0 <= elapsed <= seconds * 1000):
        raise Harness("index status store or elapsed time differs from measured workload")


def check_measurement_receipt(command, payload, seconds, workspace, workspace_id, seen):
    """Apply the same workload checks during collection and private replay."""
    if command[0] == "remember":
        check_write_receipt(payload, workspace, workspace_id, seen)
        return
    # Performance explanations have their own schema, checked in read_profiles.
    if command[0] in ("search", "pack") and "--explain-performance" in command[2:]:
        return
    data = payload["data"]
    request = data.get("request")
    if command == ["index", "status"]:
        check_index_receipt(payload, seconds, workspace)
    elif command[0] == "review":
        if (payload.get("schema") != "ee.response.v2" or data.get("command") != "review session"
                or data.get("schema") != "ee.review.session.v2" or data.get("workspacePath") != str(workspace)
                or data.get("databasePath") != str(pathlib.Path(workspace) / ".ee" / "ee.db")
                or workspace_id is None or data.get("workspaceId") != workspace_id):
            raise Harness("review session does not identify the imported corpus workspace")
    elif command[0] == "pack":
        pack = data.get("pack")
        if (not isinstance(request, dict) or request.get("query") != command[1]
                or not isinstance(pack, dict) or pack.get("query") != command[1]
                or type(request.get("maxTokens")) is not int or str(request["maxTokens"]) != command[-1]):
            raise Harness("pack task or budget differs from measured workload")
        check_pack_receipt(payload, seconds, seen)
    elif command[0] == "search":
        check_search_receipt(command, data, seconds)


def check_search_receipt(command, data, seconds):
    """Bind the returned search metrics to the workload and visible results."""
    request, metrics = data.get("request"), data.get("metrics")
    if not isinstance(request, dict) or not isinstance(metrics, dict):
        raise Harness("missing search request or metrics")
    # Skip the query itself, even when it looks like a flag. Negative-query
    # controls exercise the CLI default of ten results.
    options = command[2:]
    mode = options[options.index("--source-mode") + 1] if "--source-mode" in options else "hybrid"
    limit = options[options.index("--limit") + 1] if "--limit" in options else "10"
    if (data.get("query") != command[1] or request.get("sourceMode") != mode
            or metrics.get("sourceModeRequested") != mode
            or any(row.get("memoryScope") != "swarm" or row.get("strictScope") is not False
                   or row.get("strictSourceMode") is not False for row in (request, metrics))):
        raise Harness("search request or scope differs from measured workload")
    # A hybrid request may have used just one lane. Retention reads ask
    # explicitly for lexical results and must actually use that lane.
    applied = metrics.get("sourceModeApplied")
    if (applied not in ("hybrid", "lexical_only", "semantic_only")
            or (mode == "lexical_only" and applied != mode)
            or metrics.get("fallbackApplied") is not (applied != mode)):
        raise Harness("inconsistent search source mode or fallback")
    requested, returned = metrics.get("requestedLimit"), metrics.get("returnedCount")
    if (type(requested) is not int or str(requested) != limit
            or type(returned) is not int or not 0 <= returned <= requested
            or type(data.get("resultCount")) is not int or data["resultCount"] != returned
            or type(metrics.get("errorCount")) is not int or metrics["errorCount"] != 0):
        raise Harness("search result counts differ from measured workload")
    # RetrievalMetrics rounds to six decimal places in milliseconds.
    elapsed, reported = data.get("elapsedMs"), metrics.get("elapsedMs")
    if (type(elapsed) not in (int, float) or not 0 <= elapsed <= seconds * 1000
            or type(reported) not in (int, float) or not max(0, elapsed - 1e-6) <= reported <= elapsed + 1e-6):
        raise Harness("search elapsed time differs from measured workload")


def checked_write(data, index):
    # A queued write omits indexing costs and cannot be compared with a
    # synchronous publication at another corpus size.
    if data.get("content") != write_workload(index):
        raise Harness("write-cost observation did not persist the requested memory")
    return indexed_memory_id(data)


HOOK_LESSON = "Check the release manifest checksum before publishing any package. ee-anchor:path:src/lib.rs"
HOOK_TASK = "Validate the release manifest"


def timing_commands():
    # Mirror the standard budgets, field projection and task separator in
    # src/hooks/installer.rs. The subprocess is launched in the isolated workspace.
    fields = ["--format", "hook", "--fields", "command,ambientContext"]
    return {
        "session_start_orient": ["orient", "--workspace", ".", "--use-daemon", "--include-primer",
                                 "--fast", "--candidate-pool", "20", *fields, "--max-tokens", "1072",
                                 "--", HOOK_TASK],
        "pre_edit_recall": ["recall", "--use-daemon", "--path=src/lib.rs", "--budget-tokens", "400", *fields],
    }


def measurement_argv(command, workspace):
    if command[0] in ("orient", "recall"):
        return command
    return [*command, "--workspace", workspace, "--json"]


def timing_pair_ok(pair, cold, warm):
    return isinstance(pair, dict) and all(
        type(pair.get(key)) in (int, float) and 0 < pair[key] <= limit
        for key, limit in (("cold_seconds", cold), ("warm_seconds", warm)))


def first_pack_path(data):
    slo = data["pack"].get("slo")
    actuals = slo.get("actuals") if isinstance(slo, dict) else None
    if (not isinstance(actuals, dict)
            or not all(isinstance(data.get(k), str) and data[k].strip()
                for k in ("servingPath", "retrievalPath", "embed_backend"))
            or not all(type(actuals.get(k)) is int and actuals[k] >= 0
                       for k in ("candidateCount", "scannedCount", "elapsedMs"))):
        raise Harness("missing first-use retrieval diagnostics")
    return dict(serving=data["servingPath"], retrieval=data["retrievalPath"],
                embed_backend=data["embed_backend"], candidates=actuals["candidateCount"],
                scanned=actuals["scannedCount"], pack_elapsed_ms=actuals["elapsedMs"])


def model_receipt_advisory(code, payload, workspace):
    """Surface only the status code from this workspace, never arbitrary repair text."""
    data = success_data(payload)
    if code != 0 or data is None or payload.get("schema") != "ee.response.v2":
        return None
    root = data.get("workspace")
    warnings = payload.get("degraded")
    if (data.get("command") != "status" or not isinstance(root, dict) or root.get("root") != workspace
            or not isinstance(warnings, list) or not any(
                isinstance(warning, dict) and warning.get("code") == "embed_model_receipt_stale"
                for warning in warnings)):
        return None
    return dict(code="embed_model_receipt_stale", source="status",
                message="A missing or stale model receipt can force each CLI process to hash the weights again.",
                repair="To refresh the receipt, run ee model fetch embedding-default with EE_EMBED_MODEL_DIR "
                       "set to the same cache as EE_PROBE_MODEL_DIR if configured, then repeat the workload.")


def read_profiles(measure, query, maximum):
    """Explain separate, post-workload calls. These never replace delivery timings."""
    profiles = {}
    for command, option, limit, field, prepare, total in (
        ("pack", "--max-tokens", maximum, "maxTokens", "embedderPrepare", "total"),
        ("search", "--limit", 10, "requestedLimit", "search::embedderPrepare", "search::requestTotal"),
    ):
        argv = [command, query, option, str(limit), "--explain-performance"]
        code, payload, seconds = measure("profile." + command, argv)
        data = measured_data(command, code, payload, "")
        task, plan = data.get("query"), data.get("queryPlan")
        reads, timings = data.get("dbReads"), data.get("timings")
        if (payload.get("schema") != "ee.explain.performance.v1" or data.get("command") != command
                or not isinstance(task, dict) or task.get("textIncluded") is not False
                or task.get("fingerprint") != excerpt_hash(query)
                or type(task.get("lengthBytes")) is not int or task["lengthBytes"] != len(query.encode())
                or not isinstance(plan, dict) or type(plan.get(field)) is not int or plan[field] != limit
                or plan.get("sourceModeRequested") != "hybrid"
                or type(seconds) not in (int, float) or not 0 < seconds < math.inf
                or not isinstance(reads, dict) or not isinstance(timings, list) or not timings):
            raise Harness(f"inconsistent {command} performance explanation")
        # Search currently reports fixed operation counts. Keep them separate
        # from measured timings and never infer SQL or screening counts.
        keys = (("memoryBatchReads", "tagBatchReads", "focusStateReads", "dbOpenCount", "packRecordWrites")
                if command == "pack" else ("memoryReads", "tagReads"))
        counters = {key: reads.get(key) for key in (*keys, "indexStatusChecks", "artifactLinkReads")}
        if any(type(count) is not int or count < 0 for count in counters.values()):
            raise Harness(f"invalid {command} database counters")
        spans = {}
        for timing in timings:
            name = timing.get("name") if isinstance(timing, dict) else None
            elapsed = timing.get("elapsedMs") if isinstance(timing, dict) else None
            if (not isinstance(name, str) or not name or name in spans
                    or type(elapsed) not in (int, float) or not 0 <= elapsed < math.inf):
                raise Harness(f"invalid or duplicate {command} timing")
            spans[name] = elapsed
        # Each profile is a fresh CLI process. Its request and the phases
        # we report must each fit its wall clock. Nested spans can overlap.
        if total not in spans or any(
                spans[name] > seconds * 1000
                for name in (total, prepare, "search::candidateAdmission", "search::evidenceLiveAdmissionVisibility")
                if name in spans):
            raise Harness(f"missing {command} total or impossible profile wall time")
        # Cached and model-free paths may have no preparation span. An
        # absent measurement must stay distinct from a measured zero.
        profiles[command] = dict(wall_seconds=seconds, reported_db_reads=counters,
                                 embedder_prepare_ms=spans.get(prepare),
                                 candidate_admission_ms=spans.get("search::candidateAdmission"),
                                 evidence_visibility_ms=spans.get("search::evidenceLiveAdmissionVisibility"))
    return profiles


def hook_delivery(payload, command, workspace, memory):
    data = payload["data"]
    context = data.get("ambientContext")
    degraded = payload.get("degraded", [])
    if (payload.get("schema") != "ee.response.v2" or payload.get("fields") != "command,ambientContext"
            or command not in ("orient", "recall") or not isinstance(degraded, list)
            or any(not isinstance(d, dict) or not isinstance(d.get("code"), str) for d in degraded)
            or data.get("command") != command or not isinstance(context, dict)
            or not isinstance(context.get("text"), str)):
        raise Harness("missing managed hook context")
    text = context["text"]
    lines = text.splitlines()
    if command == "orient":
        if (f"Workspace: {workspace}" not in lines or type(context.get("budgetTokens")) is not int
                or context["budgetTokens"] != 1072
                or type(context.get("usedTokens")) is not int or not 0 < context["usedTokens"] <= 1072
                or type(context.get("omittedBlocks")) is not int or context["omittedBlocks"] < 0):
            raise Harness("orientation workspace or token budget mismatch")
        # The lesson is also the newest memory. Recency or primer delivery
        # alone cannot establish that the task retrieved it.
        delivered = any(
            line == "- " + HOOK_LESSON and i + 1 < len(lines)
            and lines[i + 1].startswith(f"  Source: ee-mem://{memory}. Why: Relevance ")
            and " via lexical match (" in lines[i + 1] for i, line in enumerate(lines))
    else:
        delivered = any(
            re.fullmatch(r"[1-9][0-9]*\. " + re.escape(memory) + r" · src/lib\.rs · semantic/fact · current", line)
            and i + 1 < len(lines) and lines[i + 1].strip() == HOOK_LESSON
            for i, line in enumerate(lines))
    return dict(delivered=delivered, text_sha256=hashlib.sha256(text.encode()).hexdigest(),
                degraded=sorted(degraded_codes(degraded)))


def measure_hooks(measure, workspace, spans):
    # An empty lookup is very fast. Only credit an actual lesson with its
    # returned identity, and reject a command that echoes it on unrelated edits.
    _, seed, _ = measure("hook_lesson", ["remember", HOOK_LESSON, "--level", "semantic",
                                        "--kind", "fact", "--no-propose-candidates"])
    data = seed["data"]
    memory = indexed_memory_id(data)
    if (data.get("content") != HOOK_LESSON
            or data.get("level") != "semantic" or data.get("kind") != "fact"):
        raise Harness("hook lesson was not persisted and indexed")
    result = dict(spans=spans, memory_id=memory, process="fresh_cli_per_call",
                  cache="first_then_repeat_no_eviction", units="seconds")
    commands = timing_commands()
    for surface, command in commands.items():
        pair = {}
        for state in ("cold", "warm"):
            name = surface + "." + state + "_seconds"
            _, payload, elapsed = measure(name, command)
            pair[state + "_seconds"] = elapsed
            pair[state] = hook_delivery(payload, command[0], workspace, memory)
        result[surface] = pair
    unrelated = ["--path=src/unrelated.rs" if arg == "--path=src/lib.rs" else arg
                 for arg in commands["pre_edit_recall"]]
    _, control, _ = measure("unrelated_edit", unrelated)
    hook_delivery(control, "recall", workspace, memory)
    text = control["data"]["ambientContext"]["text"]
    if memory in text or HOOK_LESSON in text:
        raise Harness("unrelated edit received the hook lesson")
    # Record the store's embedding identity separately from the lexical
    # orientation and path-based recall that actually delivered the lesson.
    _, status, _ = measure("hook_index", ["index", "status"])
    embedding = status["data"].get("embedding")
    if (not isinstance(embedding, dict) or embedding.get("schema") != "ee.embedding_posture.v1"
            or type(embedding.get("semantic")) is not bool
            or not all(isinstance(embedding.get(k), str) and embedding[k].strip()
                       for k in ("fast_model_id", "mode", "source"))):
        raise Harness("missing hook store embedding identity")
    result["index_embedding"] = {k: embedding[k] for k in ("fast_model_id", "mode", "semantic", "source")}
    return result


def observation_bytes(path):
    assert_no_symlink_component(path, "measurement")
    if not path.is_file():
        raise Harness("missing measurement")
    try:
        return path.read_bytes()
    except OSError as exc:
        raise Harness("unreadable measurement JSON") from exc


def read_observations(path):
    raw = observation_bytes(path)
    return parse_observation(raw), hashlib.sha256(raw).hexdigest()


def retained_measurements(report):
    root = pathlib.Path(report["root"])
    samples, digest = read_observations(root / "measurements.json")
    if (not root.is_absolute() or str(root / "ws") != report["workspace"]
            or not isinstance(samples, dict) or report["grading"]["measurement_sha256"] != digest):
        raise Harness("changed measurement file or workspace")

    # The argv records the requested workspace. Check where the CLI actually
    # wrote against the imported sessions, including at the two sibling scales.
    inspected, digest = read_observations(root / "sessions.json")
    sessions = inspection_rows(inspected, "sessions", report["import"]["sessions"], report["workspace"])
    workspace_id = sessions[0].get("workspace_id")
    if (digest != report["grading"]["supply"]["sessions_sha256"]
            or not isinstance(workspace_id, str) or not workspace_id
            or any(row.get("workspace_id") != workspace_id for row in sessions)):
        raise Harness("missing or inconsistent imported workspace")
    seen_receipts = set()

    def measure(name, command):
        sample = samples.pop(name)
        seconds = sample["seconds"]
        if (sample["argv"] != measurement_argv(command, report["workspace"])
                or type(sample["exit"]) is not int or sample["exit"] != 0
                or type(seconds) not in (int, float) or not 0 < seconds < math.inf):
            raise Harness("invalid command or wall time in retained observation")
        measured_data(command[0], sample["exit"], sample["payload"], "")
        check_measurement_receipt(command, sample["payload"], seconds, report["workspace"],
                                  workspace_id, seen_receipts)
        return sample["exit"], sample["payload"], seconds

    return measure, samples


def verified_write_point(report, measure):
    seconds, ids = [], set()
    for index in range(3):
        _, payload, elapsed = measure(f"remember.{index}", ["remember", write_workload(index)])
        ids.add(checked_write(payload["data"], index))
        seconds.append(elapsed)
    metrics = report["metrics"]["WCS"]
    records = report["corpus"]["total_records"]
    if (len(ids) != 3 or type(records) is not int or report["import"]["spans"] != records
            or type(metrics["corpus_records"]) is not int or metrics["corpus_records"] != records
            or not hmac.compare_digest(recovery_digest(metrics["remember_seconds"]), recovery_digest(seconds))
            or not hmac.compare_digest(recovery_digest(metrics["remember_p50_seconds"]),
                                       recovery_digest(sorted(seconds)[1]))):
        raise Harness("write cost differs from retained writes")
    return records, seconds


def cross_scale_cost(report, paths):
    """Bind the two other scales to the same measured candidate and workload."""
    try:
        if (len(paths) != 2
                or not re.fullmatch("[0-9a-f]{40}", report["candidate_identity"]["source"]["gitCommit"] or "")
                or not re.fullmatch("[0-9a-f]{64}", report["candidate_identity"]["binary_sha256"])
                or not re.fullmatch("[0-9a-f]{64}", report["real_index"]["binary_sha256"])):
            raise Harness("write cost requires three source-bound runs")
        refs, points, roots = [], {}, set()
        for target, path in ((1000, paths[0]), (5000, None), (50000, paths[1])):
            if target == 5000:
                other = report
            else:
                path = pathlib.Path(path).absolute()
                other, digest = read_observations(path)
                refs.append(dict(path=str(path), sha256=digest))
            root = pathlib.Path(other["root"]).resolve()
            manifest, _ = read_observations(root / "corpus" / "manifest.json")
            if (root in roots or other.get("harness_error") or other.get("harness_error_code")
                    or other.get("plausible_irrelevant_control")
                    or other["schema"] != report["schema"] or other["cass_mode"] != "real"
                    or other["candidate_identity"]["source"]["gitDirty"] is not False
                    or not hmac.compare_digest(recovery_digest(other["candidate_identity"]),
                                               recovery_digest(report["candidate_identity"]))
                    or other["real_index"]["version_drift"] is not False
                    or other["real_index"]["binary_sha256"] != report["real_index"]["binary_sha256"]
                    or other["real_index"]["data_dir"] != str(root)
                    or other["grading"]["probe_sha256"] != report["grading"]["probe_sha256"]
                    or other["grading"]["pack_tokens"] != report["grading"]["pack_tokens"]
                    or other["grading"]["supply"]["judgments_sha256"] != RETRIEVAL_DIGEST
                    or other["embedding"].get("configured") != report["embedding"].get("configured")
                    or other["corpus"]["seed"] != report["corpus"]["seed"] or "selection_replay" in other
                    or manifest["workspace"] != other["workspace"] or manifest["seed"] != report["corpus"]["seed"]
                    or manifest["target_records"] != target or other["corpus"]["target_records"] != target
                    or manifest["total_records"] != other["corpus"]["total_records"]
                    or manifest["total_records"] - manifest["sessions"][-1]["message_count"] >= target
                    or [row["id"] for row in other["per_query"]] != [row["id"] for row in report["per_query"]]):
                raise Harness("write-cost candidate, workload or scale mismatch")
            roots.add(root)
            points[target] = verified_write_point(other, retained_measurements(other)[0])
        return dict(slope=write_cost_slope([points[k] for k in sorted(points)]), runs=refs)
    except (OSError, ValueError, TypeError, KeyError, AttributeError, IndexError) as exc:
        raise Harness("incomplete write-cost observation") from exc


def measured_data(command, code, payload, err):
    """A failed observation cannot stand in for zero hits or an abstention."""
    data = success_data(payload)
    if code or data is None:
        raise Harness(f"{command} failed ({code}): {describe_envelope(payload, err)}")
    if command == "ask" and type(data.get("abstained")) is not bool:
        raise Harness("ask lacks an explicit abstention decision")
    return data


def checked_ask_citations(payload, question):
    """Read just the delivered answer, including both sides of a conflict."""
    data = payload["data"]
    if (payload.get("schema") != "ee.response.v2" or data.get("schema") != "ee.ask.v1"
            or data.get("question") != question or type(data.get("abstained")) is not bool
            or not isinstance(data.get("citations"), list)
            or "ask_extractiveness_violated" in degraded_codes(payload.get("degraded"))):
        raise Harness("inconsistent or unavailable Ask answer")
    sides = data.get("sides")
    if data["abstained"]:
        if data["citations"] or data.get("answerText") is not None or sides is not None:
            raise Harness("abstention also supplied an answer")
        return []
    if sides is not None:
        if (data.get("answerText") is not None or data["citations"]
                or not isinstance(sides, list) or len(sides) != 2):
            raise Harness("inconsistent Ask conflict sides")
    citations = []
    for answer in [data] if sides is None else sides:
        rows = answer.get("citations") if isinstance(answer, dict) else None
        if not isinstance(rows, list) or not rows:
            raise Harness("answer lacks citations")
        parts = []
        for index, row in enumerate(rows, 1):
            span = row.get("span") if isinstance(row, dict) else None
            if (not isinstance(span, dict) or type(row.get("index")) is not int or row["index"] != index
                    or not isinstance(row.get("text"), str) or not row["text"].strip()
                    or re.search(r"[\ud800-\udfff]", row["text"])
                    or type(span.get("byteStart")) is not int or span["byteStart"] < 0
                    or type(span.get("byteEnd")) is not int
                    or span["byteEnd"] - span["byteStart"] != len(row["text"].encode())):
                raise Harness("invalid Ask citation index, text or byte range")
            parts.append(f"[{index}] {row['text']}")
        if answer.get("answerText") != " ".join(parts):
            raise Harness("Ask answer differs from its citations")
        citations.extend(rows)
    return citations


def search_outcome_ok(payload):
    # Filtering every match is a legitimate negative. No usable retrieval
    # lane can produce the same empty list, so also inspect the diagnostics.
    data = payload["data"]
    hits = data.get("results")
    return (payload.get("schema") == "ee.response.v2" and data.get("command") == "search"
            and isinstance(hits, list) and type(data.get("resultCount")) is int
            and data["resultCount"] == len(hits)
            and data.get("status") == ("success" if hits else "no_results")
            and data.get("errors") == []
            and "search_unavailable" not in degraded_codes([payload.get("degraded"), data.get("degraded")]))


def measured_rows(command, code, payload, err):
    data = measured_data(command, code, payload, err)
    if command == "pack":
        request = data.get("request")
        if (not pack_envelope_ok(payload) or not isinstance(request, dict)
                or not isinstance(request.get("query"), str) or data["pack"].get("query") != request["query"]):
            raise Harness("inconsistent pack response or query")
        items = checked_pack_items(data["pack"])
        # Recovery counts repeated selections independently. A retrieval
        # measurement must not award two precision hits to the same entity.
        keys = {(row.get("memoryId"), row.get("ruleId"), row.get("evidenceSpanId")) for row in items}
        if len(keys) != len(items):
            raise Harness("duplicate identity in pack selection")
        check_rendered_evidence(data["pack"], items)
        return items
    if not search_outcome_ok(payload):
        raise Harness("inconsistent or unavailable search result")
    checked_search(data)
    return data["results"]


def markdown_explanation(value):
    """Match pack::escape_markdown_text for the prose outside transcript fences."""
    # Preserve literal slashes and intraword underscores. Decoding the rendered
    # text instead would also accept missing escapes that change its meaning.
    def word(char):
        return char.isalnum() or char == "_"

    out = []
    for line in value.split("\n"):
        prefix, digits = True, False
        for i, char in enumerate(line):
            if char == "\r":
                continue
            prev = line[i - 1] if i else ""
            after = line[i + 1:i + 2]
            escape = (char in "\\`[]" or (char == "!" and after == "[")
                      or (char == "~" and "~" in (prev, after))
                      or (char in "*_" and not (word(prev) and word(after))))
            if prefix:
                if char == "#" or (after in ("", " ", "\t") and
                                   (char in "+-" or (digits and char in ".)"))):
                    escape = True
                elif char in "-=":
                    rule = line[i:].partition("\r")[0].replace(" ", "").replace("\t", "")
                    escape = len(rule) >= (3 if char == "-" else 1) and not rule.strip(char)
                if "0" <= char <= "9":
                    digits = True
                elif char not in " \t\f":
                    prefix = False
            if escape:
                out.append("\\")
            out.append(char)
        out.append("\n")
    return html.escape("".join(out[:-1]), quote=False)


def rendered_evidence_start(text):
    """Locate the single section heading outside the renderer's fenced bodies."""
    start = fence = None
    # A Markdown reader also recognizes indented or annotated fences and
    # headings with closing hashes. The renderer only emits plain backticks
    # longer than any run in the body and an exact, unindented heading.
    marker = r"^ {0,3}(?:(`{3,}|~{3,})[^\n]*|##[ \t]+Evidence(?:[ \t]+#+)?[ \t]*\r?)$"
    for match in re.finditer(marker, text, re.MULTILINE):
        delimiter = match.group(1)
        if fence is not None:
            if match.group() == fence:
                fence = None
            elif delimiter and delimiter.startswith(fence):
                raise Harness("invalid rendered pack closing fence")
        elif delimiter:
            if match.group() != delimiter or delimiter.startswith("~"):
                raise Harness("invalid rendered pack opening fence")
            fence = delimiter
        elif match.group() != "## Evidence" or start is not None or not text.startswith("\n\n", match.end()):
            raise Harness("duplicate or malformed rendered evidence heading")
        else:
            start = match.end() + 2
    if fence is not None:
        raise Harness("unterminated rendered pack fence")
    return start


def checked_transcript_uri(item):
    """Bind the structured citation to the same imported span as the displayed text."""
    session = item["sessionId"]
    lines = f"{item['startLine']}-{item['endLine']}"
    uri = f"cass-session://{session}#L{lines}"
    # direct_evidence_pack_candidate supplies one citation. A second source
    # would receive credit in the footer without appearing in the passage.
    citations = item.get("provenance")
    if (type(item.get("sourceIndex")) is not int or item["sourceIndex"] != 1
            or not isinstance(citations, list) or len(citations) != 1 or not isinstance(citations[0], dict)):
        raise Harness("expected one indexed CASS transcript citation")
    citation = citations[0]
    if (citation.get("scheme") != "cass-session" or citation.get("uri") != uri
            or citation.get("locator") != f"L{lines}"
            or citation.get("label") != f"cass-session {session}#L{lines}"
            or citation.get("note") != f"Imported CASS transcript span {item['evidenceSpanId']} lines {lines}"):
        raise Harness("pack citation does not identify the CASS transcript span")
    return uri


def check_rendered_evidence(pack, items):
    """Verify the Markdown consumed by agent_consume_pack against the scored CASS items."""
    text, digest = pack.get("text"), pack.get("hash")
    if (not isinstance(text, str) or not isinstance(digest, str)
            or not re.fullmatch(r"blake3:[0-9a-f]{64}", digest)
            or not text.endswith(f"\n<!-- pack.hash: {digest} -->\n<!-- pack.schema: ee.response.v2 -->\n")):
        raise Harness("missing or inconsistent rendered pack identity")

    # Walk the evidence section in order. A copy in the task, another
    # ranked item or an omission must never stand in for the cited body.
    evidence = [item for item in items if item.get("entityKind") == "evidence_span"]
    offset = rendered_evidence_start(text)
    if (offset is not None) != bool(evidence):
        raise Harness("rendered evidence section disagrees with the selection")
    if offset is None:
        return
    for item in evidence:
        if (item["section"] != "evidence" or item.get("trust") != {
                "class": "cass_evidence", "subclass": "imported_transcript_excerpt", "posture": "advisory"}):
            raise Harness("unexpected section or trust for imported CASS evidence")
        content = item["content"]
        longest = max((len(run) for run in re.findall(r"`+", content)), default=0)
        fence = "`" * max(3, longest + 1)
        body = content if content.endswith("\n") else content + "\n"
        uri = checked_transcript_uri(item)
        # Fenced transcript bytes, including embedded backticks, stay literal.
        block = (f"### {item['rank']}. {item['evidenceSpanId']} ({item.get('estimatedTokens')} tokens)\n\n"
                 f"{fence}\n{body}{fence}\n\n"
                 f"**Why:** {markdown_explanation(item['why'])}\n\n"
                 "**Trust:** `cass_evidence` / `advisory`\n\n"
                 f"**Provenance:**\n- `{uri}` (cass-session)\n\n")
        if not text.startswith(block, offset):
            raise Harness("rendered evidence differs from its ranked selection")
        offset += len(block)
    if not text.startswith(("## Omitted\n", "## Peripheral Index\n", "## Degradations\n", "---\n"), offset):
        raise Harness("unexpected content after rendered evidence")


def finite_score(value):
    # math.isfinite converts integers to float and can raise OverflowError
    # on a syntactically valid JSON integer. Compare before any conversion.
    return type(value) in (int, float) and -sys.float_info.max <= value <= sys.float_info.max


def check_pack_omissions(pack, omitted_count, selected):
    # Only memory omissions are listed, capped at 50. The audit also
    # counts omitted native rules and evidence.
    total, omitted = pack.get("skippedTotal"), pack.get("skipped")
    if (type(total) is not int or not 0 <= total <= omitted_count or not isinstance(omitted, list)
            or len(omitted) != min(total, 50)):
        raise Harness("missing or inconsistent pack omissions")
    seen = set()
    for row in omitted:
        if not isinstance(row, dict):
            raise Harness("invalid skipped memory")
        memory, reason = row.get("memoryId"), row.get("reason")
        if (not isinstance(memory, str) or not MEMORY_ID_RE.fullmatch(memory)
                or reason not in ("token_budget_exceeded", "redundant_candidate", "below_relevance_floor",
                                  "excluded_by_policy", "excluded_by_filter", "contradiction_suppressed")
                or row.get("rejectedAt") not in ("candidate_filter", "selection")
                or row.get("feasible") is not (reason == "contradiction_suppressed")
                or type(row.get("tokens")) is not int or not 0 <= row["tokens"] < 2**32
                or ("couldFitWithBudget" in row and (type(row["couldFitWithBudget"]) is not int
                                                     or not 0 <= row["couldFitWithBudget"] < 2**32))):
            raise Harness("invalid skipped memory")
        # The packer can select one candidate and reject another with
        # the same ID as redundant (assemble_draft_never_selects_same_memory_id_twice).
        if reason != "redundant_candidate":
            if memory in selected or memory in seen:
                raise Harness("conflicting skipped memory")
            seen.add(memory)


def checked_pack_items(pack):
    """Verify the public selection before using it as evidence for either store."""
    items = pack.get("items") if isinstance(pack, dict) else None
    audit = pack.get("selectionAudit") if isinstance(pack, dict) else None
    if (not isinstance(items, list) or not isinstance(audit, dict)
            or type(audit.get("selectedCount")) is not int or audit["selectedCount"] != len(items)
            or type(audit.get("omittedCount")) is not int or audit["omittedCount"] < 0
            or type(audit.get("candidateCount")) is not int
            or audit["candidateCount"] != len(items) + audit["omittedCount"]):
        raise Harness("incomplete pack selection or inconsistent audit counts")
    memories, schemes = set(), set()
    source_count = 0
    for rank, row in enumerate(items, 1):
        if (not isinstance(row, dict) or not item_identity(row)
                or type(row.get("rank")) is not int or row["rank"] != rank):
            raise Harness("invalid pack identity, revision or rank")
        if "memoryId" in row:
            if not MEMORY_ID_RE.fullmatch(row["memoryId"]):
                raise Harness("invalid selected memory ID")
            memories.add(row["memoryId"])
        scores = row.get("scores")
        if (not isinstance(scores, dict) or not {"relevance", "utility"} <= scores.keys()
                or not all(finite_score(v) for v in scores.values())
                or not 0 <= scores["relevance"] <= 1 or not 0 <= scores["utility"] <= 1):
            raise Harness("missing or invalid pack scores")
        sources = row.get("provenance")
        if (not all(isinstance(row.get(k), str) and row[k].strip() for k in ("content", "why", "section"))
                or not isinstance(sources, list) or not sources
                or not all(isinstance(c, dict) and isinstance(c.get(k), str) and c[k].strip()
                           for c in sources for k in ("uri", "scheme"))):
            raise Harness("pack item lacks content, explanation or citation")
        if type(row.get("sourceIndex")) is not int or not 1 <= row["sourceIndex"] <= len(sources):
            raise Harness("invalid pack citation index")
        source_count += len(sources)
        schemes.update(c["scheme"] for c in sources)
    footer = pack.get("provenanceFooter")
    if not isinstance(footer, dict) or footer.get("schemes") != sorted(schemes):
        raise Harness("missing or inconsistent pack provenance footer")
    counts = dict(memoryCount=len(memories), sourceCount=source_count,
                  evidenceCount=sum("evidenceSpanId" in row for row in items),
                  ruleCount=sum("ruleId" in row for row in items))
    for key, count in counts.items():
        # The renderer elides only zero native counts.
        if key in ("evidenceCount", "ruleCount") and count == 0 and key not in footer:
            continue
        if type(footer.get(key)) is not int or footer[key] != count:
            raise Harness("inconsistent pack provenance " + key)
    check_pack_omissions(pack, audit["omittedCount"], memories)
    return items


def degraded_codes(payload):
    codes = set()
    for node in walk(payload):
        if isinstance(node, dict) and isinstance(node.get("code"), str):
            codes.add(node["code"])
    return codes


def rank_quality_at_10(hit_labels, relevant):
    """Binary gain per rank that introduces a new judged concept.

    A repeated concept consumes a rank without earning credit. A span that
    covers several new concepts earns one hit and retires all of them.
    """
    unseen = set(relevant)
    if not unseen:
        raise Harness("rank quality requires at least one relevant label")
    ideal = sum(1 / math.log2(rank + 1) for rank in range(1, min(10, len(unseen)) + 1))
    reciprocal_rank = dcg = 0.0
    for rank, labels in enumerate(hit_labels[:10], start=1):
        if unseen.isdisjoint(labels):
            continue
        unseen.difference_update(labels)
        if not reciprocal_rank:
            reciprocal_rank = 1 / rank
        dcg += 1 / math.log2(rank + 1)
    return reciprocal_rank, dcg / ideal


def checked_embedding(status, expected):
    """The configured cache directory alone cannot distinguish a hash fallback."""
    observed = (success_data(status) or {}).get("embedding")
    if not isinstance(observed, dict):
        raise Harness("index status did not report an embedding", "missing_embedding_identity")
    coverage = observed.get("vector_coverage")
    if not isinstance(coverage, dict):
        raise Harness("missing embedding coverage", "embedding_identity_mismatch")
    total = coverage.get("total")
    if (observed.get("fast_model_id") != expected or observed.get("mode") != "neural_local"
            or observed.get("semantic") is not True or type(total) is not int or total <= 0
            or type(coverage.get("embedded")) is not int or coverage["embedded"] != total
            or "embed_model_unavailable" in degraded_codes(status.get("degraded"))):
        raise Harness(f"expected a fully embedded local index for {expected}, observed "
                      f"{observed.get('fast_model_id')} ({observed.get('mode')})",
                      "embedding_identity_mismatch")
    return {key: observed.get(key) for key in
            ("fast_model_id", "mode", "semantic", "source", "vector_coverage")}


def recovery_digest(value):
    return hashlib.sha256(json.dumps(value, sort_keys=True, separators=(",", ":")).encode()).hexdigest()


def recovery_source_digest(payload, count, workspace):
    """Bind the private export to every inspected span, including withheld ones."""
    rows = {}
    for row in inspection_rows(payload, "evidence_spans", count, workspace):
        # The public inspector masks this column by name. Use the decision
        # from the same security metadata already checked by inspect_supply.
        policy = evidence_policy(row)
        status = policy.get("secretRedactionStatus")
        if (not isinstance(status, str) or not status
                or row.get("secret_redaction_status") not in ("<redacted>", status)):
            raise Harness("unverified source redaction decision", SUPPLY_UNKNOWN)
        record = {re.sub(r"_([a-z])", lambda match: match[1].upper(), k): v for k, v in row.items()}
        record["secretRedactionStatus"] = status
        rows[row["id"]] = record
    return recovery_digest(rows)


def check_private_export(rows, source_digest):
    if (not rows or not isinstance(source_digest, str) or not source_digest.isascii()
            or not hmac.compare_digest(recovery_digest(rows), source_digest)):
        raise Harness("private export disagrees with inspected evidence", "recovery_source_mismatch")


def recovery_evidence_assets(items, *, receipt):
    """Index evidence by path across the CLI and manifest field spellings."""
    if not isinstance(items, list):
        raise Harness("missing recovery asset list")
    assets = {}
    for asset in items:
        if not isinstance(asset, dict) or not isinstance(asset.get("path"), str):
            raise Harness("invalid recovery asset")
        name = asset["path"]
        if asset.get("kind") != "cass_evidence_spans" and not name.startswith("derived/cass/evidence-spans-"):
            continue
        size = asset.get("byteSize" if receipt else "byte_size")
        captured = asset.get("capturedAt" if receipt else "captured_at")
        digest = asset.get("hash")
        if (name in assets or asset.get("kind") != "cass_evidence_spans"
                or type(size) is not int or size <= 0
                or not isinstance(captured, str) or not captured
                or not isinstance(digest, str) or not re.fullmatch(r"blake3:[0-9a-f]{64}", digest)):
            raise Harness("duplicate or invalid evidence asset")
        assets[name] = (size, digest, captured)
    return assets


def recovery_spans(backup, workspace):
    """Score only the evidence bytes committed by this backup command."""
    store = pathlib.Path(workspace) / ".ee"
    key = backup.get("backupId")
    workspace_id = backup.get("workspaceId")
    if (backup.get("schema") != "ee.backup.create.v1" or backup.get("command") != "backup create"
            or backup.get("dryRun") is not False or backup.get("workspacePath") != str(workspace)
            or not isinstance(workspace_id, str) or not workspace_id
            or backup.get("databasePath") != str(store / "ee.db")
            or not isinstance(key, str) or not re.fullmatch(r"bk_[0-7][0-9A-HJKMNP-TV-Z]{25}", key)
            or backup.get("backupPath") != str(store / "backups" / key)
            or backup.get("manifestPath") != str(store / "backups" / key / "manifest.json")
            or not isinstance(backup.get("manifestHash"), str)
            or not re.fullmatch(r"blake3:[0-9a-f]{64}", backup["manifestHash"])):
        raise Harness("recovery backup does not identify the measured store")
    root = store / "backups" / key
    blake3_hex = importlib.import_module("check-readme-invariants").blake3_hex
    raw = observation_bytes(root / "manifest.json")
    if "blake3:" + blake3_hex(raw) != backup["manifestHash"]:
        raise Harness("recovery manifest differs from the backup receipt")
    manifest = parse_observation(raw)
    inventory = backup.get("recoveryInventory")
    if (not isinstance(manifest, dict) or manifest.get("schema") != "ee.backup.manifest.v2"
            or not isinstance(manifest.get("workspace"), dict)
            or manifest["workspace"].get("id") != workspace_id
            or manifest["workspace"].get("path") != str(workspace)
            or manifest.get("backupId") != key or manifest.get("databasePath") != backup["databasePath"]
            or backup.get("redactionLevel") not in ("none", "minimal")
            or manifest.get("redactionLevel") != backup["redactionLevel"]
            or not hmac.compare_digest(recovery_digest(manifest.get("recoveryInventory")),
                                       recovery_digest(inventory))):
        raise Harness("recovery manifest does not describe the measured backup")

    # Use only canonical, locally constructed paths, including when reading
    # the second export made directly from a restored workspace.
    assets = recovery_evidence_assets(manifest.get("derived"), receipt=False)
    if recovery_evidence_assets(backup.get("derived"), receipt=True) != assets:
        raise Harness("recovery evidence inventory differs from the backup receipt")
    expected = [f"derived/cass/evidence-spans-{index:04}.json" for index in range(len(assets))]
    directory = root / "derived" / "cass"
    assert_no_symlink_component(directory, "recovery evidence")
    if (not assets or assets.keys() != set(expected)
            or set(directory.glob("evidence-spans-*.json")) != {root / name for name in expected}):
        raise Harness("recovery evidence files disagree with the manifest")
    rows = {}
    for index, name in enumerate(expected):
        raw = observation_bytes(root / name)
        size, digest, _ = assets[name]
        if len(raw) != size or "blake3:" + blake3_hex(raw) != digest:
            raise Harness("recovery evidence bytes differ from the manifest")
        chunk = parse_observation(raw)
        if (not isinstance(chunk, dict) or chunk.get("schema") != "ee.backup.derived.cass_evidence_spans.v1"
                or type(chunk.get("chunkIndex")) is not int or chunk["chunkIndex"] != index
                or not isinstance(chunk.get("evidenceSpans"), list) or not chunk["evidenceSpans"]):
            raise Harness("unexpected recovery evidence schema")
        for row in chunk["evidenceSpans"]:
            key = row.get("id") if isinstance(row, dict) else None
            if not isinstance(key, str) or not key or key in rows:
                raise Harness("missing or duplicate evidence identity")
            if (row.get("workspaceId") != workspace_id or not isinstance(row.get("excerpt"), str)
                    or row.get("contentHash") != excerpt_hash(row["excerpt"])):
                raise Harness("recovery evidence workspace or content hash mismatch")
            rows[key] = row
    check_recovery_inventory(rows, inventory, backup["redactionLevel"])
    return rows


def check_recovery_inventory(rows, inventory, redaction):
    """Reconcile the signed inventory claims even for the post-restore re-export."""
    gaps = ("uncoveredRequiredTableCount", "uncoveredRequiredRowCount", "unclassifiedTableCount")
    if (not rows or not isinstance(inventory, dict)
            or inventory.get("schema") != "ee.backup.recovery_inventory.v2"
            or inventory.get("rowCountBasis") != "source_snapshot"
            or inventory.get("requiredRowScope") != "selected_workspace_and_shared_history"
            or inventory.get("snapshotCoverageComplete") is not True
            or inventory.get("schemaCoverageComplete") is not True
            or any(type(inventory.get(k)) is not int or inventory[k] != 0 for k in gaps)
            or not isinstance(inventory.get("tables"), list)):
        raise Harness("missing or incomplete recovery inventory")
    seen = set()
    for entry in inventory["tables"]:
        name = entry.get("table") if isinstance(entry, dict) else None
        if (not isinstance(name, str) or not name or name in seen
                or type(entry.get("rowCount")) is not int or entry["rowCount"] < 0
                or entry.get("schemaCovered") is not True or entry.get("snapshotCovered") is not True):
            raise Harness("invalid, duplicate or uncovered recovery table")
        seen.add(name)
        if name == "evidence_spans" and (entry["rowCount"] != len(rows)
                                         or entry.get("disposition") != "export_restore_required"
                                         or entry.get("coverage") != "derived_artifact_restore"):
            raise Harness("evidence table disagrees with recovery chunks")
    if "evidence_spans" not in seen:
        raise Harness("missing recovery evidence table")

    summary = inventory.get("evidenceAdmission")
    if not isinstance(summary, dict) or set(summary) != {"sourcePack", "sourceSearch", "exportedPack", "exportedSearch"}:
        raise Harness("invalid recovery admission inventory")
    check_recovery_admission(rows, summary, "exported")
    for surface in ("Pack", "Search"):
        source, exported = summary["source" + surface], summary["exported" + surface]
        if (not valid_admission_counts(source, len(rows))
                or (redaction == "none" and source != exported)
                or any(exported[k] > source[k] for k in ("admitted", "quarantined"))):
            raise Harness("impossible recovery evidence admission change")


def valid_admission_counts(counts, total):
    return (isinstance(counts, dict) and set(counts) == {"admitted", "quarantined", "denied"}
            and all(type(n) is int and n >= 0 for n in counts.values()) and sum(counts.values()) == total)


def check_recovery_admission(rows, inventory, prefix):
    if not isinstance(inventory, dict):
        raise Harness("missing recovery admission inventory")
    for surface in ("search", "pack"):
        actual = collections.Counter()
        for row in rows.values():
            decision = row.get(surface + "Eligibility")
            if decision not in ("admitted", "quarantined", "denied"):
                raise Harness("invalid recovery eligibility")
            actual[decision] += 1
        expected = inventory.get(prefix + surface.title())
        if not valid_admission_counts(expected, len(rows)) or actual != collections.Counter(expected):
            raise Harness(f"recovery spans disagree with {prefix} admission counts")


def recovery_diff(before, after):
    """Count transitions by stable ID. Equal counts do not establish equal policy."""
    transitions = collections.Counter()
    changed = unexplained = unexpected = 0
    # This CASS fixture uses structural roles and already opaque references.
    # redact_evidence preserves both, including on newly denied spans.
    redacted_fields = {
        "metadataJson", "excerpt", "contentHash",
        "canonicalExcerptHash", "canonicalProvenanceRevision", "securityPolicyEpoch",
        "secretRedactionStatus", "redactionClassesJson", "searchEligibility", "packEligibility",
    }
    for key in before.keys() & after.keys():
        old, new = before[key], after[key]
        differences = {k for k, v in old.items() if k not in new
                       or type(v) is not type(new[k]) or v != new[k]}
        if not differences and old.keys() == new.keys():
            continue
        changed += 1
        redacted = (
            old.keys() == new.keys()
            and differences <= redacted_fields
            and all(type(old[k]) is type(new[k]) is int and 0 < old[k] < 2**32 and new[k] == 0
                    for k in ("canonicalProvenanceRevision", "securityPolicyEpoch"))
            and old["canonicalExcerptHash"] == old["contentHash"]
            and new["excerpt"] == "[REDACTED]" and new["contentHash"] == excerpt_hash(new["excerpt"])
            and new["searchEligibility"] == new["packEligibility"] == "denied"
            and new.get("secretRedactionStatus") == "redacted"
            and new.get("redactionClassesJson") == '["backup_redaction"]'
            and new["canonicalExcerptHash"] is None and new.get("metadataJson") is None
        )
        unexpected += not redacted
        for surface in ("search", "pack"):
            a, b = old[surface + "Eligibility"], new[surface + "Eligibility"]
            if a == b:
                continue
            transitions[f"{surface}.{a}.{b}"] += 1
            unexplained += not redacted
    return {"missing": len(before.keys() - after.keys()), "added": len(after.keys() - before.keys()),
            "changed_revisions": changed, "transitions": dict(sorted(transitions.items())),
            "unexpected_revisions": unexpected,
            "unexplained_transitions": unexplained}


@functools.lru_cache(maxsize=4096)
def excerpt_hash(text):
    try:
        raw = text.encode()
    except UnicodeEncodeError:
        identity_error("invalid UTF-8 in evidence text")
    return "blake3:" + importlib.import_module("check-readme-invariants").blake3_hex(raw)


@functools.lru_cache(maxsize=4096)
def evidence_revision(key, content_hash, provenance, epoch):
    """Mirror StoredEvidenceSpan::pack_entity_revision using the repo's BLAKE3 reference."""
    blake3_hex = importlib.import_module("check-readme-invariants").blake3_hex
    data = (b"evidence_span" + key.encode() + content_hash.encode()
            + provenance.to_bytes(4, "little") + epoch.to_bytes(4, "little"))
    return "blake3:" + blake3_hex(data)


def check_recovered_evidence(inventory, surface, items):
    """Bind public evidence to this store's inventory, including revoked rows."""
    count = 0
    for item in items:
        if surface == "citation":
            key = item.get("evidenceId")
            if key is None and item.get("entityKind") != "evidence_span":
                continue
            if item.get("entityId") != key:
                raise Harness("inconsistent cited evidence identity")
            binding = {}
        elif surface == "pack":
            key = item.get("evidenceSpanId")
            if not key and item.get("entityKind") != "evidence_span":
                continue
            binding = {k: item.get(k) for k in ("sessionId", "startLine", "endLine")}
        else:
            key = item.get("docId")
            metadata = item.get("metadata", {})
            if not isinstance(metadata, dict):
                raise Harness("invalid search metadata")
            if (not str(key).startswith("ev_") and metadata.get("kind") != "evidence_span"
                    and metadata.get("entity_kind") != "evidence_span"
                    and item.get("entityKind") != "evidence_span"):
                continue
            binding = {
                "sessionId": metadata.get("session_id"), "startLine": metadata.get("start_line"),
                "endLine": metadata.get("end_line"), "contentHash": metadata.get("content_hash"),
                "securityPolicyEpoch": metadata.get("security_policy_epoch"),
                "canonicalProvenanceRevision": metadata.get("canonical_provenance_revision"),
            }
        span = inventory.get(key) if isinstance(key, str) else None
        # Ask visits search-admitted rows, then requires direct pack admission.
        stages = ("search", "pack") if surface == "citation" else (surface,)
        if not span or any(span.get(stage + "Eligibility") != "admitted" for stage in stages):
            raise Harness(f"{surface} returned unknown or ineligible evidence")
        provenance, epoch = span.get("canonicalProvenanceRevision"), span.get("securityPolicyEpoch")
        digest = span.get("contentHash")
        if (any(type(v) is not int or not 0 < v < 2**32 for v in (provenance, epoch))
                or not isinstance(digest, str) or not re.fullmatch(r"blake3:[0-9a-f]{64}", digest)
                or span.get("canonicalExcerptHash") != digest
                or any((str(span[k]) if surface == "search" else span[k]) != v
                       or (surface == "pack" and type(span[k]) is not type(v))
                       for k, v in binding.items())):
            raise Harness(f"{surface} evidence binding changed")
        if surface in ("pack", "citation"):
            if (item.get("entityKind") != "evidence_span"
                    or item.get("entityRevision") != evidence_revision(key, digest, provenance, epoch)):
                raise Harness(f"{surface} evidence revision changed")
        elif ("entity_revision" in metadata
              and metadata["entity_revision"] != evidence_revision(key, digest, provenance, epoch)):
            raise Harness("search evidence revision changed")
        if span["producerKind"] == "cass_import":
            locator = f"L{span['startLine']}-{span['endLine']}"
            uri = f"cass-session://{span['sessionId']}#{locator}"
            # Check the store's copy even when Ask also checks the original
            # authored record on disk. Neither can vouch for the other.
            excerpt = span.get("excerpt")
            if not isinstance(excerpt, str) or excerpt_hash(excerpt) != digest:
                identity_error("reader record differs from admitted evidence")
            if surface == "citation":
                if item.get("provenanceUri") != uri:
                    raise Harness("citation locator disagrees with its source")
                count += 1
                continue
            # Import can redact either the message or its envelope. Rebuild
            # the full reader text from this store's canonical record.
            text = reader_text(parse_observation(excerpt))
            if surface == "search":
                check_search_preview(item, span, uri, text)
                count += 1
                continue
            if checked_transcript_uri(item) != uri:
                raise Harness("pack citation does not identify the recovered CASS span")
            if item.get("content") != text:
                identity_error("pack content differs from its cited reader text")
        count += 1
    return count


def check_search_preview(hit, span, uri, text):
    """Bind the text and grouping keys used by the five-slot search replay."""
    metadata = hit["metadata"]
    # Evidence documents use search::content_preview_with_flag. Its limit
    # counts Unicode scalar values and the suffix is three ASCII periods.
    truncated = len(text) > 240
    version = span.get("screeningVersion")
    expected = dict(kind="evidence_span", producer_kind="cass_import", provenance_uri=uri,
                    content=text[:240] + ("..." if truncated else ""),
                    span_kind=span.get("spanKind"), screening_version=str(version),
                    search_eligibility=span["searchEligibility"], pack_eligibility=span["packEligibility"],
                    instruction_risk=span.get("instructionRisk"),
                    secret_redaction_status=span.get("secretRedactionStatus"))
    if (type(version) is not int or version <= 0 or metadata.get("role") != span.get("role")
            or metadata.get("content_truncated") is not truncated
            or any(not isinstance(v, str) or not v or metadata.get(k) != v for k, v in expected.items())):
        identity_error("search preview or policy differs from its cited evidence")
    # SearchReport renders the public metadata a second time. It collapses
    # whitespace before applying its own limit and emits a single ellipsis.
    visible = " ".join(expected["content"].split())
    elided = len(visible) > 240
    if (hit.get("content") != visible[:240] + ("…" if elided else "")
            or ("content_truncated" in hit) != elided
            or (elided and hit["content_truncated"] is not True)
            or hit.get("provenance") != [dict(kind="provenance_uri", uri=uri),
                                         dict(kind="search_document", docId=hit["docId"])]):
        identity_error("displayed search result differs from its cited evidence")


def observed_locations(surface, items, inventory, path_by_session, record_counts):
    """Bind every returned source, including negative controls and unscored ranks."""
    locations = [locate(item, path_by_session, record_counts) for item in items]
    if inventory is not None:
        if check_recovered_evidence(inventory, surface, items) != sum(loc is not None for loc in locations):
            identity_error(f"unbound {surface} evidence")
        for item, loc in zip(items, locations, strict=True):
            if loc is None and (surface != "search" or item.get("docId") not in path_by_session):
                identity_error(f"{surface} item without a CASS source")
    return locations


def cited_reader_bytes(corpus, location, digest):
    """Reconstruct the reader view of one authored record from generate.py."""
    relative, start, end = location
    relative = pathlib.Path(relative)
    if relative.is_absolute() or ".." in relative.parts or start != end:
        identity_error("invalid citation record path or range")
    path = pathlib.Path(corpus) / relative
    assert_no_symlink_component(path, "citation record")
    try:
        with path.open("rb") as stream:
            raw = next((line for n, line in enumerate(stream, 1) if n == start), b"")
        text = raw.removesuffix(b"\n").decode()
        if not text or excerpt_hash(text) != digest:
            identity_error("cited record differs from admitted evidence")
        return reader_text(strict_json(text)).encode()
    except (OSError, ValueError, RecursionError):
        identity_error("unreadable citation record")


def reader_text(record):
    # Ask byte offsets address TranscriptProjection::reader_text, including
    # the role prefix. The generated Claude and Codex fixtures each put one
    # message or summary on a line. Tool and reasoning records cannot qualify.
    if not isinstance(record, dict):
        identity_error("invalid citation record")
    kind = record.get("type")
    if kind == "summary":
        role, body = "summary", record.get("summary")
    else:
        codex = kind == "response_item"
        message = record.get("payload" if codex else "message")
        role = message.get("role") if isinstance(message, dict) else None
        if (role not in ("assistant", "user")
                or (codex and message.get("type") != "message")
                or (not codex and kind != role)):
            identity_error("citation is not a reader message")
        body = message.get("content")
        if codex or role == "assistant":
            block = body[0] if isinstance(body, list) and len(body) == 1 else None
            expected = {"user": "input_text", "assistant": "output_text"}[role] if codex else "text"
            if not isinstance(block, dict) or block.get("type") != expected:
                identity_error("citation is not a reader text block")
            body = block.get("text")
    if not isinstance(body, str) or not body.strip():
        identity_error("empty or invalid citation body")
    return f"{role}: {body}"


def observed_ask(payload, question, inventory, sources, counts, corpus):
    citations = checked_ask_citations(payload, question)
    locations = observed_locations("citation", citations, inventory, sources, counts)
    if inventory is not None:
        for citation, loc in zip(citations, locations, strict=True):
            digest = inventory[citation["evidenceId"]]["contentHash"]
            reader = cited_reader_bytes(corpus, loc, digest)
            span = citation["span"]
            if reader[span["byteStart"]:span["byteEnd"]] != citation["text"].encode():
                identity_error("Ask quote differs from its cited reader bytes")
    return citations, locations


def recovery_versions(content):
    # The generated corpus varies package versions between otherwise similar
    # incidents. Never fold digits when deciding equivalence.
    return [recovery_digest(v) for v in re.findall(r"(?<![\d.])\d+\.\d+\.\d+(?!\d)", content)]


REPLAY_DEPTHS = (5, 20, 25, 40, 50)
REPLAY_ARMS = ("raw", "hash", "session", "content")


def replay_ranks(hits, mode):
    """Pick five slots using public fields only. Every source keeps its own rank."""
    if mode not in REPLAY_ARMS:
        raise Harness("unknown search replay mode")
    groups, fixed = {}, set()
    for rank, hit in enumerate(hits, 1):
        # A verified session summary is not a span. It can neither supply
        # a concept nor fill a slot vacated by an equivalent evidence hit.
        if hit["docId"].startswith("sess_"):
            fixed.add(rank)
            groups[rank] = [rank]
            continue
        md = hit["metadata"]
        if md.get("search_eligibility") != "admitted":
            raise Harness("replay requires independently admitted search hits")
        # A protected or incomplete representation cannot establish identity.
        # Session diversity is a control, never a claim of equivalence.
        scope = tuple(md.get(k) for k in (
            "producer_kind", "span_kind", "role", "security_policy_epoch", "screening_version",
            "instruction_risk", "canonical_provenance_revision", "pack_eligibility"))
        value = md.get({"raw": "", "hash": "content_hash", "session": "session_id",
                        "content": "content"}[mode])
        if (mode == "raw" or not isinstance(value, str) or not value.strip()
                or not all(isinstance(field, str) and field for field in scope)
                or md.get("content_truncated") is not False or md.get("secret_redaction_status") != "clean"
                or md.get("instruction_risk") != "none" or md.get("producer_kind") != "cass_import"):
            key = rank
        else:
            key = (scope, value)
        groups.setdefault(key, []).append(rank)
    first = [members[0] for members in groups.values() if members[0] not in fixed]
    skipped = sorted(rank for members in groups.values() for rank in members[1:])
    movable = iter(first + skipped)
    ranks = [r if r in fixed else next(movable) for r in range(1, min(len(hits), 5) + 1)]
    return {"ranks": ranks, "groups": list(groups.values())}


def replay_selection(hits, labels, required, distractors, pack_costs, *,
                     baseline_request=None, depths=REPLAY_DEPTHS):
    """Grade after selection. Prefix supply and retrieval admission are distinct."""
    def score(pool, judgments, ranks):
        covered, versions, costs = set(), set(), []
        lexical = noise = 0
        for rank in ranks:
            hit, concepts = pool[rank - 1], judgments[rank - 1]
            noise += bool(concepts & distractors)
            body = hit.get("metadata", {}).get("content") or ""
            versions.update(recovery_versions(body))
            if (concepts & required) - covered:
                # Count lexical units only on the first hit for a needed concept.
                # Retain the actual pack token cost separately where measured.
                lexical += len(re.findall(r"\w+|[^\w\s]", body))
                costs.append(pack_costs.get(hit["docId"]))
            covered.update(concepts & required)
        return covered, versions, dict(distractors=noise, useful_lexical_tokens=lexical,
                                       useful_pack_tokens=sum(costs) if None not in costs else None)

    original, original_labels = (hits[:5], labels[:5]) if baseline_request is None else baseline_request
    baseline, base_versions, base_counts = score(
        original, original_labels, replay_ranks(original, "raw")["ranks"])
    results = {}
    for depth in depths:
        available = set().union(*labels[:depth]) & required
        arms = {}
        for mode in REPLAY_ARMS:
            picked = replay_ranks(hits[:depth], mode)
            reached, versions, counts = score(hits, labels, picked["ranks"])
            arms[mode] = dict(picked, **counts, covered=sorted(reached),
                              gained=sorted(reached - baseline), lost=sorted(baseline - reached),
                              displaced=sorted(available - reached),
                              version_mentions_gained=len(versions - base_versions),
                              version_mentions_lost=len(base_versions - versions))
        results[str(depth)] = dict(available=sorted(available), arms=arms)
        if baseline_request is not None:
            results[str(depth)]["baseline"] = dict(
                base_counts, covered=sorted(baseline), ranked_ids=[hit["docId"] for hit in original])
    return results


def measure_replay(ee, workspace, env, query, inventory, path_by_session, record_counts,
                   equivalents, required, distractors, items, keep_root):
    """Measure actual request costs separately from slicing a single ordered list."""
    costs, rankings, locations = {}, {}, {}
    for limit in (5, 40, 50):
        capture = {}
        path = os.path.join(keep_root, f"replay-{query['id']}-{limit}.json") if keep_root else None
        code, payload, _, err = run_ee(
            ee, ["search", query["query"], "--workspace", workspace, "--limit", str(limit), "--json"],
            env, workspace, capture=capture, capture_path=path)
        hits = measured_rows("search", code, payload, err)
        if payload["data"].get("query") != query["query"] or len(hits) > limit:
            raise Harness("replay returned a different task or exceeded the requested limit")
        locs = observed_locations("search", hits, inventory, path_by_session, record_counts)
        capture.update(count=len(hits), fallback=payload["data"].get("fallbackReason"),
                       degraded=sorted(degraded_codes(payload.get("degraded"))))
        costs[str(limit)] = capture
        rankings[limit] = hits
        locations[limit] = locs
        event("selection_replay", id=query["id"], limit=limit, **capture)
    hits = rankings[50]
    if not hits:
        raise Harness("no positive search candidates for replay", SUPPLY_UNKNOWN)
    ids = [row["docId"] for row in hits]
    # Selection never sees the label set, grade or query. Keep all citations
    # addressable by 1-based rank, even for a non-representative group member.
    labels = {k: [labels_hit(loc, equivalents) for loc in locs] for k, locs in locations.items()}
    pack_costs = {row["evidenceSpanId"]: row.get("estimatedTokens")
                  for row in items if "evidenceSpanId" in row}
    # A different limit can change which documents enter the ranking. Keep
    # the frozen-list control separate from the costed five-to-forty change.
    native = replay_selection(rankings[40], labels[40], required, distractors, pack_costs,
                              baseline_request=(rankings[5], labels[5]), depths=(40,))["40"]
    native["baseline"]["locators"] = locations[5]
    native["ranked_ids"] = [row["docId"] for row in rankings[40]]
    native["locators"] = locations[40]
    return {"costs": costs, "ranked_ids": ids, "locators": locations[50],
            "native_40": native,
            "prefix_equal": {str(k): [r["docId"] for r in rankings[k]] == ids[:k] for k in (5, 40)},
            "depths": replay_selection(hits, labels[50], required, distractors, pack_costs)}


def incident_deltas(blocks):
    """Paired bootstrap over whole incidents. Copies never become new samples."""
    values = [sum(deltas) / len(deltas) for _, deltas in sorted(blocks.items()) if deltas]
    result = dict(incidents=len(values), wins=sum(v > 0 for v in values),
                  losses=sum(v < 0 for v in values), ties=values.count(0),
                  mean=sum(values) / len(values) if values else None, interval95=None)
    if len(values) >= 2:
        rng = random.Random(43)
        samples = sorted(sum(rng.choices(values, k=len(values))) / len(values) for _ in range(10000))
        result["interval95"] = [samples[249], samples[9749]]
    return result


def replay_summary(rows, scenario_of, locators, path_by_session):
    observations = [q["replay"] for q in rows]

    def aggregate(depth):
        result = {"available": sum(len(item["available"]) for item in depth)}
        for mode in REPLAY_ARMS:
            arms = [item["arms"][mode] for item in depth]
            result[mode] = {key: sum(len(arm[key]) for arm in arms)
                            for key in ("covered", "gained", "lost", "displaced")}
            for key in ("distractors", "useful_lexical_tokens", "version_mentions_gained",
                        "version_mentions_lost"):
                result[mode][key] = sum(arm[key] for arm in arms)
        return result

    totals = {d: aggregate([item["depths"][d] for item in observations])
              for d in map(str, REPLAY_DEPTHS)}
    native = [item["native_40"] for item in observations]
    direct = aggregate(native)
    direct["baseline"] = {
        "covered": sum(len(item["baseline"]["covered"]) for item in native),
        "distractors": sum(item["baseline"]["distractors"] for item in native),
        "different_prefix": [q["id"] for q, item in zip(rows, native, strict=True)
                             if item["baseline"]["ranked_ids"] != item["ranked_ids"][:5]]}
    costs = {}
    for limit in ("5", "40", "50"):
        samples = [item["costs"][limit] for item in observations]
        costs[limit] = dict(p95_seconds=sorted(s["seconds"] for s in samples)[math.ceil(.95 * len(samples)) - 1],
                            bytes=sum(s["bytes"] for s in samples),
                            fallbacks=sum(bool(s["fallback"]) for s in samples))
    return {"queries": len(rows), "costs": costs, "depths": totals, "native_40": direct,
            "content_at_40": paired_content(rows, scenario_of, locators, path_by_session, native=False),
            "native_content_at_40": paired_content(rows, scenario_of, locators, path_by_session, native=True)}


def paired_content(rows, scenario_of, locators, path_by_session, *, native):
    # Only grade the frozen selection after rankings are final. A gain in
    # mean coverage cannot justify surfacing unrelated or obsolete advice.
    blocks = collections.defaultdict(dict)
    unrelated, lost, changed_versions = [], [], []
    for q in rows:
        replay = q["replay"]
        pool = replay["native_40"] if native else replay
        original = pool["baseline"]["ranked_ids"] if native else pool["ranked_ids"][:5]
        arm = (pool if native else replay["depths"]["40"])["arms"]["content"]
        incidents = {locators[label]["slug"] for label in q["relevant_labels"]}
        # One question spans Clippy and rustfmt. Keep both source families in
        # one resampling block for all questions, including the singletons.
        block = {"lint" if slug in ("clippy-deny-warnings", "fmt-rule-and-noise") else slug
                 for slug in incidents}
        if len(block) != 1:
            raise Harness("unreviewed cross-incident query", SUPPLY_UNKNOWN)
        split = q["concepts"]["incident_split"]
        blocks[split].setdefault(block.pop(), []).append(len(arm["gained"]) - len(arm["lost"]))
        for rank in arm["ranks"]:
            doc_id = pool["ranked_ids"][rank - 1]
            if doc_id in original:
                continue
            loc = pool["locators"][rank - 1]
            path = path_by_session[doc_id] if loc is None else loc[0]
            if scenario_of[path] not in incidents:
                unrelated.append(q["id"])
                break
        if arm["lost"]:
            lost.append(q["id"])
        if arm["version_mentions_lost"] or arm["version_mentions_gained"]:
            changed_versions.append(q["id"])
    paired = {name: incident_deltas(block) for name, block in blocks.items()}
    return {"paired": paired, "new_off_incident": unrelated,
            "lost_required": lost, "changed_version_mentions": changed_versions}


def recovery_selection(pack):
    """Retain order and exact revisions, never raw excerpts, paths or query text."""
    ranked, scores, citations, versions = [], [], [], []
    items = checked_pack_items(pack)
    pack_token_counts({"pack": pack}, items, RECOVERY_TOKENS)
    for row in items:
        identity = row.get("evidenceSpanId") or row.get("memoryId") or row.get("ruleId")
        ranked.append(recovery_digest([identity, row.get("entityRevision"), row["section"], row["content"]]))
        citations.append(recovery_digest([row["sourceIndex"], row["provenance"]]))
        scores.append(recovery_digest(row["scores"]))
        versions.extend(recovery_versions(row["content"]))
    return {"ranked": ranked, "scores": scores, "citations": citations,
            "versions": versions,
            "candidates": pack["selectionAudit"]["candidateCount"],
            "omissions": recovery_digest([pack["skippedTotal"], pack["skipped"]])}


def recovery_pack_delta(before, after):
    """Use the same comparison across stores and within a repeated read."""
    a, b = before["ranked"], after["ranked"]
    first = next((i for i, (x, y) in enumerate(zip(a, b), 1) if x != y),
                 min(len(a), len(b)) + 1 if len(a) != len(b) else None)
    left, right = collections.Counter(a), collections.Counter(b)
    return {"first_rank_delta": first,
            "version_multiset_changed": collections.Counter(before["versions"]) != collections.Counter(after["versions"]),
            "added": sum((right - left).values()), "missing": sum((left - right).values()),
            "different": [k for k in before if before[k] != after[k]]}


def recovery_omissions(items, source, restored, inventory):
    """Separate withdrawn evidence from missing selections that remain eligible.

    A changed ranking can also displace other admitted items. These counts
    describe the missing source rows, without inferring why they lost rank.
    """
    remaining = collections.Counter(restored["ranked"])
    admitted = []
    missing = {group: {"items": 0, "versioned": 0}
               for group in ("withheld", "still_admitted", "non_evidence")}
    if len(items) != len(source["ranked"]):
        raise Harness("source recovery selection is incomplete")
    for rank, (item, digest) in enumerate(zip(items, source["ranked"]), 1):
        if remaining[digest]:
            remaining[digest] -= 1
            continue
        key = item.get("evidenceSpanId")
        group = "non_evidence"
        if key:
            if key not in inventory:
                raise Harness("missing source evidence in recovered inventory")
            group = "still_admitted" if inventory[key]["packEligibility"] == "admitted" else "withheld"
            if group == "still_admitted":
                admitted.append((rank, key, item["scores"]["relevance"] > 0))
        missing[group]["items"] += 1
        missing[group]["versioned"] += bool(recovery_versions(item["content"]))
    before, after = set(source["versions"]), set(restored["versions"])
    summary = {"missing_by_eligibility": missing, "distinct_versions_lost": len(before - after),
               "distinct_versions_gained": len(after - before)}
    # Keep identities in memory only until the separate search observation.
    return summary, admitted


def recovery_omission_ranks(admitted, before, after, lost_support):
    """Join lost selections to public search without inferring internal admission."""
    left = {key: i for i, key in enumerate(before[0], 1)}
    right = {key: i for i, key in enumerate(after[0], 1)}
    return [dict(pack_rank=rank, positive_relevance=scored, supports_lost_concept=key in lost_support,
                 source_search_rank=left.get(key), restored_search_rank=right.get(key))
            for rank, key, scored in admitted]


def recovery_selected_ranks(items):
    """Index the checked rows by raw typed identity, independent of revision."""
    selected = {}
    for item in items:
        key = item.get("evidenceSpanId") or item.get("ruleId") or item["memoryId"]
        selected.setdefault((item.get("entityKind", "memory"), key), item["rank"])
    return selected


# Hold the recovery workload constant even if available host memory changes
# between subprocesses. Earlier retrieval measurements retain their defaults.
# Optional later retention writes use the same pinned source workspace.
RECOVERY_PROFILE = "workstation"
RECOVERY_POOL = 96
RECOVERY_TOKENS = 1600


def recovery_pack_clock(instant):
    """Reproduce the explicit v7 reference_time component from src/core/context.rs."""
    if not isinstance(instant, str):
        raise ValueError("missing recovery time")
    when = datetime.datetime.fromisoformat(instant)
    if when.tzinfo != datetime.timezone.utc or when.isoformat(timespec="milliseconds") != instant:
        raise ValueError("expected a UTC recovery time with millisecond precision")
    canonical = instant.removesuffix("+00:00") + "Z"
    fields = (b"schema", b"ee.pack.hash_input.v7", b"component", b"reference_time",
              b"mode", b"explicit", b"instant", canonical.encode())
    encoded = b"".join(len(field).to_bytes(8, "little") + field for field in fields)
    digest = importlib.import_module("check-readme-invariants").blake3_hex(encoded)
    epoch = datetime.datetime(1970, 1, 1, tzinfo=datetime.timezone.utc)
    return dict(recency_minute=(when - epoch) // datetime.timedelta(minutes=1),
                reference_time="blake3:" + digest)


def recovery_explanation(data, key, task_hash, budget, used, selected):
    """Bind a native why-not result to its target and the observed restored pack.

    Keep only closed-vocabulary decisions and a rank. Neither the CLI's free
    text nor its entity IDs, provenance and repair commands enter the report.
    """
    frontier = data.get("tokenBudgetFrontier")
    if (data.get("schema") != "ee.why_not_selected.v2"
            or data.get("entity") != {"kind": "evidence_span", "id": key}
            or data.get("taskHash") != task_hash or data.get("selected") is not False
            or not isinstance(frontier, dict) or type(used) is not int or not 0 <= used <= budget
            or type(frontier.get("maxTokens")) is not int or frontier["maxTokens"] != budget
            or type(frontier.get("usedTokens")) is not int or frontier["usedTokens"] != used):
        raise Harness("recovery explanation disagrees with its request or selection")
    reason = data.get("primaryReason")
    stages = {
        "candidate_filter": ("excluded_by_filter", "excluded_by_scope", "excluded_by_redaction",
                             "excluded_by_validity_window", "excluded_by_policy",
                             "omitted_by_score_floor", "represented_by_incident_card"),
        "selection": ("omitted_by_token_budget", "omitted_by_result_limit", "represented_by_other_item"),
        "retrieval": ("not_retrieved", "omitted_by_candidate_pool"),
        "degraded_index": ("not_retrieved_due_to_degraded_index",),
    }
    stage = data.get("retrievalStageReached")
    source = "reconstructed" if reason in ("not_retrieved", "not_retrieved_due_to_degraded_index") else "authoritative"
    if (not isinstance(stage, str) or reason not in stages.get(stage, ())
            or data.get("reasonSource") != source):
        raise Harness("unrecognized or inconsistent recovery explanation")
    result = dict(reason=reason, stage=stage, source=source)
    if reason == "omitted_by_candidate_pool":
        cutoff = data.get("candidatePoolCutoff")
        if (not isinstance(cutoff, dict) or type(cutoff.get("rank")) is not int
                or type(cutoff.get("limit")) is not int or cutoff["limit"] != RECOVERY_POOL
                or cutoff["rank"] <= cutoff["limit"] or "scores" in data):
            raise Harness("missing or inconsistent recovery candidate cutoff")
        result.update(candidate_rank=cutoff["rank"], candidate_limit=cutoff["limit"])
    elif "candidatePoolCutoff" in data:
        raise Harness("unexpected recovery candidate cutoff")
    if reason in ("represented_by_other_item", "represented_by_incident_card"):
        rep = data.get("representedBy")
        if (not isinstance(rep, dict) or rep.get("kind") not in ("memory", "rule", "evidence_span")
                or not isinstance(rep.get("id"), str) or not rep["id"] or rep["id"] == key):
            raise Harness("missing or invalid recovery representative")
        rank = selected.get((rep["kind"], rep["id"]))
        if data.get("representativeSelected") is not (rank is not None):
            raise Harness("recovery representative disagrees with the restored selection")
        result["representative_rank"] = rank
    elif "representedBy" in data or "representativeSelected" in data:
        raise Harness("unexpected recovery representative")
    return result


def recovery_support(items, required, path_by_session, record_counts, equivalents):
    """Use the same exact record judgments as the primary pack measurement."""
    spans = collections.defaultdict(set)
    versions = set()
    for item in items:
        loc = locate(item, path_by_session, record_counts)
        for label in labels_hit(loc, equivalents) & required:
            spans[label].add(item["evidenceSpanId"])
            versions.update((label, v) for v in recovery_versions(item["content"]))
    return spans, versions


def recovery_lost_support(source, restored):
    """A missing row matters to coverage only if no equivalent made the restored pack."""
    before, after = source[0], restored[0]
    return {key for label in before.keys() - after.keys() for key in before[label]}


def recovery_support_diff(source, restored, inventory):
    """Only classify evidence actually selected in the source pack.

    A missing fact may still have other eligible support outside either pack.
    Repeated citations count once. A version change within one concept must
    stay visible even if another concept mentions the displaced version.
    """
    before, old_versions = source
    after, new_versions = restored
    lost = before.keys() - after.keys()
    still_admitted = sum(any(inventory[key]["packEligibility"] == "admitted" for key in before[label])
                         for label in lost)
    return {"source": len(before), "restored": len(after), "gained": len(after.keys() - before.keys()),
            "lost": len(lost), "lost_with_admitted_source_hit": still_admitted,
            "lost_only_withheld_source_hits": len(lost) - still_admitted,
            "concept_version_pairs_lost": len(old_versions - new_versions),
            "concept_version_pairs_gained": len(new_versions - old_versions)}


def checked_search(data):
    """Check a public search and return its ordered identities and stable scores."""
    hits = data.get("results")
    if (not isinstance(hits, list) or type(data.get("resultCount")) is not int
            or data["resultCount"] != len(hits)):
        raise Harness("incomplete search result list")
    ranked, scores = [], {}
    for hit in hits:
        identity = hit.get("docId") if isinstance(hit, dict) else None
        if (not isinstance(identity, str) or not identity or identity in scores
                or not identity.isprintable() or any(c.isspace() for c in identity)):
            raise Harness("missing or duplicate search identity")
        values = {}
        for field in ("lexicalScore", "fastScore", "relevanceScore", "score"):
            value = hit.get(field)
            if field in ("score", "relevanceScore") and value is None:
                raise Harness(f"missing required search {field}")
            # A hybrid result may come from only one lane. Preserve omission
            # independently of an explicit null and of a numeric zero.
            if field not in hit:
                continue
            if value is not None and not finite_score(value):
                raise Harness("invalid search score")
            values[field] = value
        ranked.append(identity)
        scores[identity] = values
    return ranked, scores


def recovery_search_diff(before, after):
    """Compare scores by document identity, never by their rank positions."""
    a, left = before
    b, right = after
    common = left.keys() & right.keys()
    absent = object()
    changes = {field: sum(left[key].get(field, absent) != right[key].get(field, absent)
                          for key in common)
               for field in ("lexicalScore", "fastScore", "relevanceScore", "score")}
    first = next((i for i, pair in enumerate(zip(a, b), 1) if pair[0] != pair[1]),
                 min(len(a), len(b)) + 1 if len(a) != len(b) else None)
    return {"source_count": len(a), "restored_count": len(b), "shared": len(common),
            "first_rank_delta": first, "missing": len(a) - len(common), "added": len(b) - len(common),
            "changed_scores": changes, "source_digest": recovery_digest(before),
            "restored_digest": recovery_digest(after)}


def recovery_observation(phase, rc, body, seconds, *, clock=None, query=None):
    """Keep failure diagnostics without retaining a query, path, or error message."""
    def label(value):
        return value if isinstance(value, str) and re.fullmatch("[a-z][a-z0-9_]{0,63}", value) else None

    data = body.get("data") if isinstance(body, dict) else None
    status = label(data.get("status")) if isinstance(data, dict) else None
    receipt = {"phase": phase, "exit": rc, "status": status, "seconds": seconds}
    if not rc and success_data(body) is not None:
        if body.get("schema") != "ee.response.v2":
            receipt["error_code"] = "recovery_envelope_mismatch"
            return receipt, None
        operation = phase.partition(".")[2].partition(".")[0]
        if operation == "pack":
            if not pack_envelope_ok(body):
                receipt["error_code"] = "recovery_envelope_mismatch"
                return receipt, None
            request, pack = data.get("request"), data.get("pack")
            budget = pack.get("budget")
            audit = pack.get("selectionAudit")
            if (not isinstance(request, dict) or not isinstance(budget, dict)
                    or not isinstance(audit, dict) or "status" in data
                    or type(request.get("candidatePool")) is not int or request["candidatePool"] != RECOVERY_POOL
                    or type(request.get("maxTokens")) is not int or request["maxTokens"] != RECOVERY_TOKENS
                    or type(budget.get("maxTokens")) is not int or budget["maxTokens"] != RECOVERY_TOKENS
                    or type(budget.get("usedTokens")) is not int or not 0 <= budget["usedTokens"] <= RECOVERY_TOKENS
                    or type(audit.get("budgetUsed")) is not int or audit["budgetUsed"] != budget["usedTokens"]):
                receipt["error_code"] = "recovery_pack_limits_mismatch"
                return receipt, None
            receipt.update(candidate_pool=request["candidatePool"], pack_tokens=budget["maxTokens"])
            snapshot = pack.get("snapshotIdentity")
            components = snapshot.get("components") if isinstance(snapshot, dict) else None
            minute = request.get("recencyReferenceUnixMinute")
            if (clock is None or type(minute) is not int or minute != clock["recency_minute"]
                    or not isinstance(components, dict) or snapshot.get("inputSchema") != "ee.pack.hash_input.v7"
                    or components.get("referenceTime") != clock["reference_time"]):
                receipt["error_code"] = "recovery_pack_clock_mismatch"
                return receipt, None
            receipt.update(recency_minute=minute, reference_time=components["referenceTime"])
            if not query or request.get("query") != query or pack.get("query") != query:
                receipt["error_code"] = "recovery_query_mismatch"
                return receipt, None
        elif operation == "search":
            runtime = data.get("profileRuntime")
            if (not isinstance(runtime, dict) or runtime.get("activeProfile") != RECOVERY_PROFILE
                    or runtime.get("source") != "workspace_config"):
                receipt["error_code"] = "recovery_profile_mismatch"
                return receipt, None
            receipt.update(operating_profile=runtime["activeProfile"], profile_source=runtime["source"])
            if not query or data.get("query") != query:
                receipt["error_code"] = "recovery_query_mismatch"
                return receipt, None
            if not search_outcome_ok(body) or len(data["results"]) > 60:
                receipt["error_code"] = "recovery_search_outcome_mismatch"
                return receipt, None
        return receipt, data
    error = body.get("error") if isinstance(body, dict) else None
    error = error if isinstance(error, dict) else {}
    code = label(error.get("code"))
    receipt["error_code"] = code or "unknown"
    # Current storage errors have no structured pin timing. The numeric hint
    # is diagnostic only. Refusal above never depends on a message match.
    if code == "storage":
        pin = re.search(r"lifecycle deadline elapsed after (\d{1,12})ms \(budget (\d{1,12})ms\)",
                        str(error.get("message", "")))
        if pin:
            receipt.update(pin_age_ms=int(pin[1]), pin_budget_ms=int(pin[2]))
    return receipt, None


def compare_recovery(ee, workspace, env, queries, report, *, source_digest, path_by_session, record_counts,
                     equivalents, workers=1):
    """Exercise both backup modes on generated data. Never change the source policy."""
    if workers not in (1, 2, 3):
        raise Harness("recovery requires one to three isolated stores in flight")
    report["workers"] = workers
    # The recovery regression was observed at this fixed budget. It is a
    # separate workload from the main retrieval run's --pack-tokens.
    report.update(pack_tokens=RECOVERY_TOKENS, candidate_pool=RECOVERY_POOL,
                  operating_profile=RECOVERY_PROFILE)
    pack_args = ("--max-tokens", str(RECOVERY_TOKENS), "--candidate-pool", str(RECOVERY_POOL))
    pin_override = env.get("EE_READ_POOL_MAX_PIN_SECONDS")
    if pin_override is not None and not re.fullmatch("[0-9]{1,12}", pin_override):
        raise Harness("invalid recovery read snapshot lifetime")
    report["pin_override_seconds"] = int(pin_override) if pin_override is not None else None
    receipts = report["commands"] = []
    clock = None

    def observe(phase, ws, *args):
        start = time.monotonic()
        try:
            rc, body, seconds, _ = run_ee(ee, [*args, "--workspace", ws, "--json"], env, ws)
        except Harness as error:
            return ({"phase": phase, "exit": None, "status": None,
                     "seconds": time.monotonic() - start, "error_code": error.code or "unknown"}, None)
        query = args[1] if args[0] in ("pack", "search") else None
        return recovery_observation(phase, rc, body, seconds, clock=clock, query=query)

    def require_success(receipt, data):
        if data is None:
            raise Harness(f"recovery command failed at {receipt['phase']} "
                          f"(exit {receipt['exit']}, {receipt['error_code']})", "recovery_command_failed")
        return data

    def call(phase, ws, *args):
        receipt, data = observe(phase, ws, *args)
        receipts.append(receipt)
        return require_success(receipt, data)

    stores = {"source": workspace}

    def query_stores(phase, *args):
        # No overlapping operations on the same database. Complete one round
        # before the next and record every started operation in store order.
        if workers == 1:
            return {name: call(f"{name}.{phase}", ws, *args) for name, ws in stores.items()}
        with concurrent.futures.ThreadPoolExecutor(max_workers=workers) as pool:
            jobs = {name: pool.submit(observe, f"{name}.{phase}", ws, *args) for name, ws in stores.items()}
            results = {name: job.result() for name, job in jobs.items()}
        receipts.extend(receipt for receipt, _ in results.values())
        return {name: require_success(*result) for name, result in results.items()}

    inventories = {}
    checked = report["checked_evidence"] = {}
    original = None
    for mode in ("none", "minimal"):
        backup = call(mode + ".create", workspace, "backup", "create", "--redaction", mode)
        if backup.get("status") != "completed" or backup.get("redactionLevel") != mode:
            raise Harness("backup did not honor requested redaction")
        rows = recovery_spans(backup, workspace)
        if original is None:
            check_private_export(rows, source_digest)
            report["source_spans_checked"] = len(rows)
            original = rows
            inventories["source"] = rows
        inventories[mode] = rows
        delta = recovery_diff(original, rows)
        report[mode] = {"export": delta, "inventory": backup["recoveryInventory"]["evidenceAdmission"]}
        check_recovery_admission(original, report[mode]["inventory"], "source")
        if (delta["missing"] or delta["added"] or delta["unexpected_revisions"]
                or delta["unexplained_transitions"]):
            raise Harness("export lost evidence or changed eligibility without a redaction revision")
        verified = call(mode + ".verify", workspace, "backup", "verify", backup["backupPath"])
        issues = sorted(degraded_codes(verified.get("issues")))
        report[mode]["verify_issues"] = issues
        reduced = bool(delta["transitions"])
        expected_status = "degraded" if reduced else "verified"
        if (verified.get("schema") != "ee.backup.verify.v1" or verified.get("command") != "backup verify"
                or verified.get("backupId") != backup["backupId"] or verified.get("backupPath") != backup["backupPath"]
                or verified.get("manifestHash") != backup["manifestHash"] or verified.get("status") != expected_status
                or issues != (["backup_evidence_admission_reduced"] if reduced else [])):
            raise Harness("backup verification status or issues did not match the actual policy delta")
        side = stores[mode] = tempfile.mkdtemp(prefix="restore-" + mode + "-",
                                              dir=os.path.dirname(workspace))
        restored = call(mode + ".restore", workspace, "backup", "restore", backup["backupPath"],
                        "--side-path", side)
        if (restored.get("schema") != "ee.backup.restore.v1" or restored.get("command") != "backup restore"
                or restored.get("backupId") != backup["backupId"] or restored.get("backupPath") != backup["backupPath"]
                or restored.get("dryRun") is not False or restored.get("sidePath") != side
                or restored.get("restoredDatabasePath") != str(pathlib.Path(side) / ".ee" / "ee.db")
                or restored.get("sourceManifestHash") != backup["manifestHash"]
                or restored.get("status") != ("degraded" if reduced else "completed")
                or restored.get("importStatus") != "completed"
                or sorted(degraded_codes(restored.get("degraded"))) != issues
                or not isinstance(restored.get("counts"), dict)
                or type(restored["counts"].get("evidenceSpansRestored")) is not int
                or restored["counts"]["evidenceSpansRestored"] != len(rows)):
            raise Harness("restore status, source manifest or evidence count mismatch")
        reread = call(mode + ".inventory", side, "backup", "create", "--redaction", "none")
        if reread.get("redactionLevel") != "none" or reread.get("status") != "completed":
            raise Harness("missing restored private inventory")
        actual = recovery_diff(rows, recovery_spans(reread, side))
        report[mode]["restore"] = actual
        if any(actual.values()):
            raise Harness("restored identities, revisions or policy differ from the export")
    for name, ws in stores.items():
        # Only generated workspaces reach this point. Never replace a
        # pre-existing configuration, including one returned by restore.
        directory = os.path.join(ws, ".ee")
        assert_no_symlink_component(directory, "recovery workspace")
        try:
            with open(os.path.join(directory, "config.toml"), "x", encoding="utf-8") as config:
                config.write(f'[profile]\nselected = "{RECOVERY_PROFILE}"\n')
        except OSError as error:
            raise Harness(f"cannot pin recovery profile for {name}",
                          "recovery_profile_unavailable") from error
        checked[name] = {"pack": 0, "search": 0}
        if call(name + ".rebuild", ws, "index", "rebuild").get("status") != "success":
            raise Harness("recovered index rebuild did not succeed")
    instant = report["as_of"] = datetime.datetime.now(datetime.timezone.utc).isoformat(timespec="milliseconds")
    clock = recovery_pack_clock(instant)
    comparisons = report["comparisons"] = []
    admitted = {}
    restored_packs = {}
    for q in queries:
        selections = {}
        evidence = {}
        for attempt in (1, 2):
            responses = query_stores(f"pack.{q['id']}.{attempt}", "pack", q["query"], "--read-only",
                                     "--as-of", instant, *pack_args)
            for name, data in responses.items():
                if "ledgerPackId" in data:
                    raise Harness("read-only recovery pack returned a persisted receipt")
                selection = recovery_selection(data.get("pack"))
                check_rendered_evidence(data["pack"], data["pack"]["items"])
                count = check_recovered_evidence(inventories[name], "pack", data["pack"]["items"])
                checked[name]["pack"] += count
                if attempt == 2 and (selections[name] != selection or evidence[name] != count):
                    # A later replay may be stable. Keep the original difference
                    # without storing query text, excerpts or citations.
                    previous = selections[name]
                    report["repeat_mismatch"] = {
                        "query_id": q["id"], "store": name, **recovery_pack_delta(previous, selection),
                        "attempt_digests": [{k: recovery_digest(v) for k, v in attempt_data.items()}
                                            for attempt_data in (previous, selection)],
                    }
                    raise Harness(f"non-repeatable recovery pack for {name} on {q['id']}",
                                  "recovery_pack_not_repeatable")
                selections[name], evidence[name] = selection, count
        source = selections["source"]
        required = set(q["relevant"])
        support = {name: recovery_support(data["pack"]["items"], required, path_by_session,
                                          record_counts, equivalents)
                   for name, data in responses.items()}
        for mode in ("none", "minimal"):
            other = selections[mode]
            concepts = recovery_support_diff(support["source"], support[mode], inventories[mode])
            omissions, missing = recovery_omissions(
                responses["source"]["pack"]["items"], source, other, inventories[mode])
            admitted[q["id"], mode] = missing, recovery_lost_support(support["source"], support[mode])
            if missing:
                pack = responses[mode]["pack"]
                selected = recovery_selected_ranks(pack["items"])
                restored_packs[q["id"], mode] = pack["selectionAudit"]["budgetUsed"], selected
            comparisons.append({"query_id": q["id"], "mode": mode, **recovery_pack_delta(source, other),
                                "source_count": len(source["ranked"]), "restored_count": len(other["ranked"]),
                                "source_evidence": evidence["source"], "restored_evidence": evidence[mode],
                                **omissions,
                                "required_concepts": {"required": len(required), **concepts},
                                "source_digests": {k: recovery_digest(v) for k, v in source.items()},
                                "restored_digests": {k: recovery_digest(v) for k, v in other.items()}})
        event("recovery_query", id=q["id"], comparisons=len(comparisons))
    report["divergent"] = sum(bool(row["different"]) for row in comparisons)
    if not comparisons or not any(row["source_count"] and row["restored_count"]
                                  for row in comparisons if row["mode"] == "none"):
        raise Harness("recovery lacks a nonempty private selection control")
    # CLI search can record retrieval audits. Finish all read-only pack
    # comparisons before observing this separate retrieval surface. It can
    # establish visible drift, not prove the packer's internal candidate set.
    rows = {(row["query_id"], row["mode"]): row for row in comparisons}
    for q in queries:
        observed = {}
        evidence = {}
        responses = query_stores(f"search.{q['id']}", "search", q["query"],
                                 "--as-of", instant, "--limit", "60")
        for name, data in responses.items():
            observed[name] = checked_search(data)
            evidence[name] = check_recovered_evidence(inventories[name], "search", data["results"])
            checked[name]["search"] += evidence[name]
        for mode in ("none", "minimal"):
            row = rows[q["id"], mode]
            delta = recovery_search_diff(observed["source"], observed[mode])
            delta.update(source_evidence=evidence["source"], restored_evidence=evidence[mode])
            row["search"] = delta
            missing, lost_support = admitted[q["id"], mode]
            row["admitted_omission_ranks"] = recovery_omission_ranks(
                missing, observed["source"], observed[mode], lost_support)
            row["first_observed_difference"] = (
                "search" if delta["source_digest"] != delta["restored_digest"]
                else "pack" if row["different"] else None)
        event("recovery_search", id=q["id"])
    report["search_divergent"] = sum(row["first_observed_difference"] == "search" for row in comparisons)
    if not any(row["search"]["shared"] for row in comparisons if row["mode"] == "none"):
        raise Harness("recovery lacks a shared private search result")
    if any(count == 0 for store in checked.values() for count in store.values()):
        raise Harness("recovery lacks a positive evidence control on a required surface")

    # Run explanations last, only for still-admitted losses. A duplicate
    # occurrence or a changed revision can disappear while the ID remains
    # selected. An identity-level why-not cannot explain that difference.
    for q in queries:
        for mode in ("none", "minimal"):
            missing, _ = admitted[q["id"], mode]
            if not missing:
                continue
            used, selected = restored_packs[q["id"], mode]
            ranks = rows[q["id"], mode]["admitted_omission_ranks"]
            task_hash = importlib.import_module("check-readme-invariants").blake3_hex(q["query"].encode())
            for entry, (rank, key, _) in zip(ranks, missing, strict=True):
                retained = selected.get(("evidence_span", key))
                if retained is not None:
                    entry["same_identity_rank"] = retained
                    continue
                receipt, data = observe(f"{mode}.why_not.{q['id']}.{rank}", stores[mode],
                                        "why-not", key, "--task", q["query"], "--as-of", instant, *pack_args)
                entry["command"] = receipt
                entry["explanation"] = recovery_explanation(
                    require_success(receipt, data), key, task_hash, report["pack_tokens"], used, selected)
            event("recovery_explanations", id=q["id"], mode=mode, omissions=len(missing))


def apply_plausible_irrelevant_control(metrics):
    """Mutate a metric summary as if packs were flooded with readable, plausible
    but judged-irrelevant prose (bd-reality-core-convergence-1azkt.50).

    UTR stays high (>= 0.99, zero JSON scaffolding) and named-distractor FAR
    stays low (<= 0.05, because the injected prose is not one of the explicitly
    labelled distractors), yet exact relevance and query coverage collapse.
    The relevance gate in evaluate_enforced_metrics must reject this.
    """
    mutated = json.loads(json.dumps(metrics))
    far = dict(mutated.get("FAR") or {})
    far["packed_items"] = max(2000, far.get("packed_items") or 2000)
    far["distractor_items"] = min(far.get("distractor_items") or 0, int(far["packed_items"] * 0.01))
    far["value"] = round(far["distractor_items"] / far["packed_items"], 4)
    far["relevant_items"] = 0
    mutated["FAR"] = far
    utr = dict(mutated.get("UTR") or {})
    utr["value"] = max(0.995, utr.get("value") or 0.995)
    mutated["UTR"] = utr
    mutated["pack_scenario_precision"] = {"value": 0.0}
    mutated["pack_exact_precision"] = {"value": 0.0}
    coverage = mutated.get("pack_query_coverage") or {}
    mutated["pack_query_coverage"] = {"value": 0.0, "relevant_queries": 0,
                                      "queries": coverage.get("queries", 40)}
    mutated["pack_precision"] = {
        "value": 0.0,
        "definition": "packed items from a session holding a judged-relevant record / packed items",
        "items_per_pack": round(far["packed_items"] / 40.0, 2),
    }
    return mutated


def retention_snapshot(workspace):
    store = pathlib.Path(workspace) / ".ee"

    def generation(directory):
        metadata, _ = read_observations(directory / "meta.json")
        if not isinstance(metadata, dict) or metadata.get("schema") != "ee.index_metadata.v2":
            raise Harness("missing published index metadata")
        # Logical bytes count each named file once per generation. Never
        # follow links or silently skip errors in an incomplete inventory.
        pending = [directory]
        size = 0
        while pending:
            with os.scandir(pending.pop()) as entries:
                for entry in entries:
                    if entry.is_dir(follow_symlinks=False):
                        pending.append(entry.path)
                    elif entry.is_file(follow_symlinks=False):
                        size += entry.stat(follow_symlinks=False).st_size
                    else:
                        raise Harness("unexpected entry in published index")
        return dict(generation=metadata.get("generation"), logical_bytes=size)

    try:
        state = {"index": generation(store / "index")}
        with os.scandir(store) as entries:
            for entry in entries:
                if entry.name == "index.previous" or entry.name.startswith("index.previous."):
                    if not entry.is_dir(follow_symlinks=False):
                        raise Harness("unexpected retained index entry")
                    state[entry.name] = generation(pathlib.Path(entry.path))
    except OSError as exc:
        raise Harness("retained index inventory unreadable") from exc
    return state


def retained_index_name(name):
    # Keep the same canonical sequence as src/core/index_retention_names.rs.
    if name == "index.previous":
        return True
    if not isinstance(name, str) or not re.fullmatch(r"index\.previous\.[0-9]{3,10}", name):
        return False
    number = int(name.rsplit(".", 1)[1])
    return 0 < number <= 4294967295 and name == f"index.previous.{number:03}"


def measure_retention(measure, snapshot):
    """Replay the same baseline and per-write observations in the capsule verifier."""
    def published(number):
        state = snapshot()
        if not isinstance(state, dict) or "index" not in state:
            raise Harness(f"missing retention inventory at publication {number}")
        for name, row in state.items():
            if ((name != "index" and not retained_index_name(name))
                    or not isinstance(row, dict) or type(row.get("generation")) is not int
                    or not 0 <= row["generation"] < 2 ** 64
                    or type(row.get("logical_bytes")) is not int or row["logical_bytes"] <= 0):
                raise Harness(f"invalid retention inventory at publication {number}")
        live = state["index"]
        old = sorted(((row["generation"], row["logical_bytes"])
                      for name, row in state.items() if name != "index"), reverse=True)
        if len({g for g, _ in old}) != len(old) or any(g >= live["generation"] for g, _ in old):
            raise Harness(f"duplicate or future retained generation at publication {number}")
        return (live["generation"], live["logical_bytes"]), old, {
            name: row["generation"] for name, row in state.items()}

    previous, history, directories = published(0)
    samples, written, readbacks = [], set(), {}
    for number in range(1, 201):
        content = f"Generation retention sample {number}: verify the published index."
        _, payload, elapsed = measure(f"retention.{number}", [
            "remember", content, "--level", "semantic", "--kind", "fact"])
        data = payload["data"]
        memory = indexed_memory_id(data)
        if (data.get("content") != content or data.get("level") != "semantic"
                or data.get("kind") != "fact" or memory in written):
            raise Harness(f"retention write {number} did not index a distinct memory")
        written.add(memory)
        if number in (1, 100, 200):
            readbacks[number] = (memory, content)
        live, retained, directories = published(number)
        if live[0] <= previous[0]:
            raise Harness(f"retention write {number} did not advance the index")
        # Directory suffixes are recycled. Match each displaced generation
        # and its size, even if two changes cancel out in the total. Keep
        # excess copies visible to the separate upper-bound check.
        expected = [previous, *history]
        if len(retained) < min(2, len(expected)) or retained != expected[:len(retained)]:
            raise Harness(f"retention write {number} lost or changed a rollback generation")
        samples.append(dict(write=number, generation=live[0], retained=len(retained),
                            retained_generations=[g for g, _ in retained], index_logical_bytes=live[1],
                            retained_logical_bytes=sum(size for _, size in retained), seconds=elapsed))
        previous, history = live, retained

    # A metadata advance alone does not prove that the live index can
    # retrieve the earliest, middle and newest writes after reclamation.
    for number, (memory, content) in readbacks.items():
        code, payload, _ = measure(f"retention.read.{number}", [
            "search", content, "--source-mode", "lexical_only", "--limit", "5"])
        hits = measured_rows("search", code, payload, "")
        data = payload["data"]
        request = data.get("request")
        hit = next((row for row in hits if row["docId"] == memory), {})
        metadata = hit.get("metadata")
        sources = hit.get("provenance")
        if (data.get("query") != content or len(hits) > 5
                or not isinstance(request, dict) or request.get("sourceMode") != "lexical_only"
                or hit.get("memoryId") != memory or hit.get("source") != "lexical"
                or hit.get("content") != content or not isinstance(metadata, dict)
                or metadata.get("content") != content or metadata.get("content_truncated") is not False
                or metadata.get("level") != "semantic" or metadata.get("kind") != "fact"
                or not isinstance(sources, list) or not all(isinstance(s, dict) for s in sources)
                or [s.get("docId") for s in sources if s.get("kind") == "search_document"] != [memory]):
            raise Harness(f"retention readback did not recover write {number}")
    # A publication may recycle directory suffixes. Read-only searches must
    # preserve the exact mapping even when generations and byte counts match.
    if published("after readback") != (previous, history, directories):
        raise Harness("retention readback changed the index inventory")
    return samples


def retention_inventory_ok(samples, index):
    """Reconcile a summary row with the preceding verified publications."""
    row = samples[index]
    history = row.get("retained_generations")
    size = row.get("retained_logical_bytes")
    if (not isinstance(history, list) or not history or len(history) != row["retained"]
            or any(type(g) is not int or not 0 <= g < row["generation"] for g in history)
            or history != sorted(set(history), reverse=True)
            or type(row.get("index_logical_bytes")) is not int or row["index_logical_bytes"] <= 0
            or type(size) is not int or size < len(history)):
        return False
    if index == 0:
        # The baseline is available only during raw measurement replay.
        return True
    previous = samples[index - 1]
    if history != [previous["generation"], previous["retained_generations"][0]]:
        return False
    older_bytes = size - previous["index_logical_bytes"]
    if index == 1:
        # The baseline's live copy is now the fallback. Its individual
        # size is known only if it was the sole copy at the first write.
        if previous["retained"] == 1:
            return older_bytes == previous["retained_logical_bytes"]
        return 0 < older_bytes < previous["retained_logical_bytes"]
    return older_bytes == samples[index - 2]["index_logical_bytes"]


def evaluate_enforced_metrics(metrics, total_records, query_count, enforce_latency=False):
    """Evaluate §16.5 outcome metrics against bd-reality-core-convergence-1azkt.50 thresholds.

    Returns a dict with per-check rows and a `failures` list for checks in
    `state == "enforce"`.
    """
    checks = []
    failures = []

    def record(name, state, observed, threshold, passed):
        row = {
            "check": name,
            "state": state,
            "observed": observed,
            "threshold": threshold,
            "passed": bool(passed),
        }
        checks.append(row)
        if state == "enforce" and not passed:
            failures.append(row)

    utr_val = (metrics.get("UTR") or {}).get("value")
    record("real_corpus_pack_usefulness_utr", "enforce", utr_val, ">= 0.95",
           type(utr_val) in (int, float) and 0.95 <= utr_val <= 1)

    far_obj = metrics.get("FAR") or {}
    far_val = far_obj.get("value")
    packed, distractors, relevant = (far_obj.get(key) for key in (
        "packed_items", "distractor_items", "relevant_items"))
    valid_total = type(packed) is int and packed > 0
    record("real_corpus_admission_far", "enforce", far_val, "<= 0.05",
           type(far_val) in (int, float) and 0 <= far_val <= 0.05
           and valid_total and type(distractors) is int and 0 <= 20 * distractors <= packed
           and far_val == round(distractors / packed, 4))

    distractors_top5 = (metrics.get("equivalent_recall_at_5") or {}).get("distractors_in_top5")
    record("real_corpus_top5_no_distractors", "enforce", distractors_top5, "== 0",
           type(distractors_top5) is int and distractors_top5 == 0)

    scen_hit = (metrics.get("scenario_hit_at_5") or {}).get("value")
    record("real_corpus_scenario_hit_at_5", "enforce", scen_hit, ">= 0.85",
           type(scen_hit) in (int, float) and 0.85 <= scen_hit <= 1)

    if "eligible_concepts" in metrics:
        for stage in ("search", "pack"):
            counts = metrics["eligible_concepts"][stage]
            single, multi = counts["single"], counts["multi"]
            record(f"real_corpus_{stage}_concept_completeness", "enforce", counts,
                   "at least half of single and at least one multi-concept task complete",
                   single["tasks"] > 0 and 2 * single["complete"] >= single["tasks"]
                   and multi["complete"] >= 1
                   and single["tasks"] + multi["tasks"] + counts["no_supply"] == query_count)

    exact_prec = (metrics.get("pack_exact_precision") or {}).get("value")
    coverage = metrics.get("pack_query_coverage") or {}
    relevant_queries = coverage.get("relevant_queries")
    # Preserve the half-query acceptance floor, counting each task only once.
    # Many copies of a correct answer to one task cannot compensate for misses.
    min_relevant_queries = max(1, (query_count + 1) // 2)
    record(
        "real_corpus_pack_relevance_survival",
        "enforce",
        {"pack_exact_precision": exact_prec, "relevant_queries": relevant_queries,
         "queries": coverage.get("queries")},
        f"pack_exact_precision >= 0.05 and relevant_queries >= {min_relevant_queries}/{query_count}",
        type(exact_prec) in (int, float)
        and 0.05 <= exact_prec <= 1.0
        and valid_total and type(relevant) is int and relevant <= packed <= 20 * relevant
        and exact_prec == round(relevant / packed, 4)
        and type(relevant_queries) is int
        and min_relevant_queries <= relevant_queries <= min(relevant, query_count)
        and type(coverage.get("queries")) is int
        and coverage["queries"] == query_count,
    )

    pap = metrics.get("PAP") or {}
    pap_prec = pap.get("precision")
    pap_rec = pap.get("recall")
    pap_polluted = pap.get("polluted")
    record(
        "real_corpus_learn_quality",
        "enforce",
        {"precision": pap_prec, "recall": pap_rec, "polluted": pap_polluted},
        "precision >= 0.70, recall >= 0.70, polluted == 0",
        type(pap_prec) in (int, float) and 0.70 <= pap_prec <= 1
        and type(pap_rec) in (int, float) and 0.70 <= pap_rec <= 1
        and type(pap_polluted) is int and pap_polluted == 0,
    )

    latency = metrics.get("TTFUC") or {}
    ttfuc_p50 = latency.get("pack_p50_seconds")
    latency_state = "enforce" if enforce_latency else "report"
    # A healthy median can hide an expensive second invocation. Report the
    # actual failing observation, including the CLI wall and pack stage clocks.
    record("real_corpus_latency", latency_state, latency, "p50 and first <= 2 s, repeat <= 0.4 s at 5k",
           type(ttfuc_p50) in (int, float) and 0 < ttfuc_p50 <= 2.0
           and type(total_records) is int and 5000 <= total_records < 5100 and latency.get("useful") is True
           and latency.get("process") == "fresh_cli_per_call"
           and latency.get("cache") == "first_then_repeat_no_eviction" and latency.get("units") == "seconds"
           and timing_pair_ok(latency, 2, 0.4))
    if "hooks" in metrics or enforce_latency:
        hooks = metrics.get("hooks") or {}
        record("real_corpus_hook_budget", latency_state, hooks, "lesson delivered first <= 1 s, repeat <= 0.3 s at 5k",
               type(hooks.get("spans")) is int and hooks["spans"] == total_records
               and 5000 <= total_records < 5100
               and all(timing_pair_ok(hooks.get(k), 1, 0.3)
                       and all(isinstance(hooks[k].get(state), dict) and hooks[k][state].get("delivered") is True
                               for state in ("cold", "warm")) for k in timing_commands()))

    wcs_slope = (metrics.get("WCS") or {}).get("slope")
    wcs_state = "enforce" if wcs_slope is not None else "report"
    record("real_corpus_wcs_slope", wcs_state, wcs_slope, "<= 0.15",
           type(wcs_slope) in (int, float) and -math.inf < wcs_slope <= 0.15)
    if "retention" in metrics:
        samples = metrics["retention"]
        valid = isinstance(samples, list) and all(
            isinstance(row, dict) and type(row.get("write")) is int and row["write"] == number
            and type(row.get("generation")) is int and 0 <= row["generation"] < 2 ** 64
            and type(row.get("retained")) is int and row["retained"] >= 0
            and retention_inventory_ok(samples, number - 1)
            and type(row.get("seconds")) in (int, float) and 0 < row["seconds"] < math.inf
            for number, row in enumerate(samples, 1)
        )
        writes = len(samples) if isinstance(samples, list) else 0
        generations = [row["generation"] for row in samples] if valid else []
        peak = max((row["retained"] for row in samples), default=None) if valid else None
        record("real_corpus_retention", "enforce", {"writes": writes, "peak": peak},
               "200 advancing publications keeping the newest two generations when available",
               valid and writes == 200 and peak <= 2
               and all(a < b for a, b in zip(generations, generations[1:])))

    return {
        "checks": checks,
        "enforced_count": sum(1 for c in checks if c["state"] == "enforce"),
        "failed_count": len(failures),
        "failures": failures,
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--ee")
    parser.add_argument("--real-cass", metavar="PATH",
                        help="index and measure with the pinned cass executable in a private home")
    parser.add_argument("--cass-sha256", metavar="HEX", help="trusted SHA-256 of the real cass executable")
    parser.add_argument("--target-records", type=int, default=0)
    parser.add_argument("--seed", type=int, default=43)
    parser.add_argument("--out")
    parser.add_argument("--queries", choices=["all", "evaluation"], default="all")
    parser.add_argument("--expect-fast-model-id", metavar="ID",
                        help="require this exact neural_local index model and full vector coverage "
                             "before and after retrieval. This checks the model, it does not select it")
    parser.add_argument("--pack-tokens", type=int, default=3000)
    parser.add_argument("--keep", action="store_true")
    parser.add_argument("--mode", choices=["report", "enforce"], default="report",
                        help="report mode exits 0 on any valid measurement; enforce mode exits 1 "
                             "when any enforced §16.5 outcome metric misses its threshold (.50)")
    parser.add_argument("--enforce", action="store_true",
                        help="shorthand for --mode enforce")
    parser.add_argument("--enforce-latency", action="store_true",
                        help="time first and repeated pack, orient and recall calls on the 5k workload")
    parser.add_argument("--wcs-runs", nargs=2, metavar=("SMALL", "LARGE"),
                        help="retained 1k and 50k real-CASS summary.json paths for the 5k write slope")
    parser.add_argument("--qualify-retention", action="store_true",
                        help="measure 200 indexed writes and verify lexical readback of writes 1, 100 and 200")
    parser.add_argument("--compare-recovery", action="store_true",
                        help="compare fixed-time packs and searches on the workstation profile (96 candidates, 1600 tokens), "
                             "then explain still-admitted evidence omissions with why-not")
    parser.add_argument("--selection-replay", action="store_true",
                        help="compare five-slot choices on real CASS search prefixes and measure request costs")
    parser.add_argument("--recovery-workers", type=int, choices=(1, 2, 3), default=1,
                        help="query independent recovery stores concurrently (default 1, one request per store)")
    parser.add_argument("--plausible-irrelevant-control", action="store_true",
                        help="negative control (.50): flood packs with readable, plausible but "
                             "judged-irrelevant prose while leaving UTR and named-distractor FAR "
                             "within target; enforce mode must reject it")
    parser.add_argument("--self-test", action="store_true",
                        help="validate the probe's own platform, diagnostic, env and fail-closed "
                             "behaviour; with --ee it also runs the end-to-end controls")
    parser.add_argument("--negative-control", action="store_true",
                        help="skip the import so every metric is a legitimate zero; the "
                             "fail-closed guard must then fire (exit 2), never publish 0.0")
    args = parser.parse_args()

    if args.wcs_runs and (not args.real_cass or not args.keep or args.target_records != 5000
                          or args.queries != "all" or args.selection_replay or args.negative_control
                          or args.plausible_irrelevant_control):
        parser.error("--wcs-runs requires --real-cass --keep --target-records 5000 and all queries")
    if args.selection_replay and (not args.real_cass or args.negative_control or args.self_test
                                  or args.enforce or args.mode != "report"):
        parser.error("--selection-replay requires a real CASS measurement in report mode")
    if args.recovery_workers != 1 and not args.compare_recovery:
        parser.error("--recovery-workers requires --compare-recovery")
    if bool(args.real_cass) != bool(args.cass_sha256):
        parser.error("--real-cass and --cass-sha256 must be supplied together")
    if args.cass_sha256 and not re.fullmatch("[a-fA-F0-9]{64}", args.cass_sha256):
        parser.error("--cass-sha256 must be a 64-digit hexadecimal SHA-256")
    if args.expect_fast_model_id is not None and (not args.expect_fast_model_id.strip() or args.self_test):
        parser.error("--expect-fast-model-id requires a nonempty ID and a probe run with --ee")
    if args.self_test:
        if args.real_cass:
            parser.error("--real-cass requires a probe run with --ee")
        return self_test(os.path.abspath(args.ee) if args.ee else None, keep=args.keep)
    if not args.ee:
        parser.error("--ee is required unless --self-test is given")

    mode = "enforce" if args.enforce else args.mode
    ee = os.path.abspath(args.ee)
    root = allocate_physical_root()
    out = args.out or os.path.join(root, "out")
    os.makedirs(out, exist_ok=True)
    workspace = os.path.join(root, "ws")
    corpus = os.path.join(root, "corpus")
    os.makedirs(workspace)
    summary = {"schema": "ee.real_corpus_probe.v2", "mode": mode, "ee": ee,
               "cass": os.path.abspath(args.real_cass) if args.real_cass else "stub:scripts/real_shape_corpus/cass_fixture.py",
               "cass_mode": "real" if args.real_cass else "emulator",
               # Recorded so a failed run is inspectable: with --out or --keep the
               # root survives, and the workspace under it is the store whose
               # readiness surfaces can then be queried by hand.
               "root": root, "workspace": workspace, "metrics": {}}
    samples = {}

    def retain_measurements():
        if not args.keep or not samples:
            return
        path = os.path.join(root, "measurements.json")
        try:
            with open(path, "x", encoding="utf-8") as stream:
                json.dump(samples, stream, allow_nan=False)
            summary["grading"]["measurement_sha256"] = file_sha256(path)
        except (OSError, ValueError) as exc:
            raise Harness("could not retain the private CLI measurements") from exc
        finally:
            samples.clear()

    try:
        manifest = generate.generate(corpus, workspace, args.seed, args.target_records)
        problems = generate.validate(corpus)
        if problems:
            raise Harness("corpus shape precheck failed: " + "; ".join(problems[:5]))
        judgments, _ = read_observations(pathlib.Path(corpus) / "judgments.json")
        if not hmac.compare_digest(recovery_digest(judgments["retrieval"]), RETRIEVAL_DIGEST):
            raise Harness("unreviewed retrieval judgments", SUPPLY_UNKNOWN)
        locators = manifest["labels"]
        originals = label_index({label: [where] for label, where in locators.items()})
        equivalents = label_index(manifest["label_instances"])
        record_counts = {s["path"]: s["message_count"] for s in manifest["sessions"]}
        summary["corpus"] = {
            "manifest_schema": manifest["schema"], "judgments_schema": judgments["schema"],
            "seed": args.seed, "total_records": manifest["total_records"], "target_records": args.target_records,
            "digest": generate.tree_digest(corpus), "digest_algorithm": "blake2b-256",
        }
        summary["grading"] = {
            "schema": "ee.real_shape_cass.grading.v2", "label_scope": "exact_equivalent_records",
            "identity_join": "stored_session_source_path",
            "concepts": len(manifest["label_instances"]),
            "record_locations": sum(len(rows) for rows in manifest["label_instances"].values()),
            "note": "Original-only recall remains diagnostic. Seeded exact equivalents are graded; "
                    "adjacent unlabeled turns receive no exact credit. Pack survival requires "
                    "exact precision >= 0.05 and at least one relevant record for half the queries.",
        }
        event("corpus", sessions=len(manifest["sessions"]), records=manifest["total_records"])

        # Neither connector should inherit the caller's CASS, Git or agent
        # configuration. Select model settings explicitly below.
        env = {
            "PATH": os.environ.get("PATH", os.defpath), "TMPDIR": root,
            "HOME": os.path.join(root, "home"), "XDG_CONFIG_HOME": os.path.join(root, "xdg", "config"),
            "XDG_DATA_HOME": os.path.join(root, "xdg", "data"), "XDG_CACHE_HOME": os.path.join(root, "xdg", "cache"),
            "XDG_STATE_HOME": os.path.join(root, "xdg", "state"), "XDG_RUNTIME_DIR": os.path.join(root, "xdg", "run"),
            "NO_COLOR": "1",
        }
        env["USERPROFILE"] = env["HOME"]
        for key in ("HOME", "XDG_CONFIG_HOME", "XDG_DATA_HOME", "XDG_CACHE_HOME", "XDG_STATE_HOME", "XDG_RUNTIME_DIR"):
            os.makedirs(env[key], mode=0o700, exist_ok=True)
        indexed_root, indexed_counts = corpus, None
        if args.real_cass:
            indexed_root = root
            summary["real_index"], indexed_counts = provision_real_cass(
                args.real_cass, args.cass_sha256.lower(), corpus, root, workspace, env, manifest)
        else:
            env.update({"EE_CASS_BINARY": install_cass_fixture(root),
                        "CASS_FIXTURE_ROOT": corpus, "CASS_FIXTURE_LOG": os.path.join(out, "cass-fixture.log")})
        model_cache = os.environ.get("EE_PROBE_MODEL_DIR")
        download = os.environ.get("EE_PROBE_EMBED_DOWNLOAD")
        embedding = model_env(model_cache, download)
        env.update(embedding)
        summary["embedding"] = {"configured": embedding or "ee defaults (nothing set)"}

        if args.real_cass:
            try:
                binary_hash = file_sha256(ee)
            except OSError:
                raise Harness("cannot identify the candidate executable", SUPPLY_UNKNOWN) from None
        v_code, v_payload, _, _ = run_ee(ee, ["version", "--json"], env, workspace)
        v_data = success_data(v_payload)
        if v_code == 0 and v_data is not None:
            build = v_data["build"] if isinstance(v_data.get("build"), dict) else {}
            summary["candidate_identity"] = {
                "version": v_data.get("version"),
                "targetTriple": build.get("targetTriple"),
                "source": v_data.get("source"),
                "frankenStack": build.get("frankenStack"),
            }
        if args.real_cass:
            if v_code or v_data is None or not isinstance(v_data.get("source"), dict):
                raise Harness("missing candidate version", SUPPLY_UNKNOWN)
            summary["candidate_identity"]["binary_sha256"] = binary_hash
            summary["grading"]["probe_sha256"] = file_sha256(__file__)

        code, payload, elapsed, err = run_ee(ee, ["init", "--workspace", workspace, "--json"], env, workspace)
        event("init", exit=code, seconds=round(elapsed, 3))
        if code != 0 or success_data(payload) is None:
            raise Harness(f"ee init failed ({code}): {describe_envelope(payload, err)}")

        inventory = source_digest = None
        workspace_id = None  # The empty-store negative control skips the import.
        if args.negative_control:
            # Deliberately leave the store empty while the corpus on disk stays
            # non-empty. Every downstream metric is then a legitimate zero, which
            # is exactly the reading this probe used to publish as a product
            # failure -- so zero_guard MUST fire, and --self-test asserts it does.
            path_by_session = {}
            summary["import"] = {"status": "skipped",
                                 "reason": "negative control: the fail-closed guard must fire"}
            event("import", skipped="negative_control")
        else:
            code, payload, elapsed, err = run_ee(
                ee, ["import", "cass", "--workspace", workspace, "--limit", "100000", "--json"], env, workspace, timeout=7200)
            with open(os.path.join(out, "import.json"), "w", encoding="utf-8") as stream:
                json.dump(payload, stream, indent=1)
            event("import", exit=code, seconds=round(elapsed, 3))
            if code != 0 or success_data(payload) is None:
                raise Harness(f"ee import cass failed ({code}): {describe_envelope(payload, err)}")
            inspected = {}
            for table, count in (("workspaces", 1), ("sessions", len(manifest["sessions"]))):
                inspect_code, inspected[table], _, inspect_err = run_ee(
                    ee, ["db", "inspect", table, "--workspace", workspace,
                         "--limit", str(count + 1), "--json"], env, workspace)
                if inspect_code != 0 or inspected[table] is None:
                    raise Harness(f"session identity inspection failed: "
                                  f"{describe_envelope(inspected[table], inspect_err)}",
                                  code=IDENTITY_ERROR)
            stored_workspace = inspection_rows(inspected["workspaces"], "workspaces", 1, workspace)[0]
            if (stored_workspace.get("path") != workspace
                    or not isinstance(stored_workspace.get("id"), str) or not stored_workspace["id"]):
                identity_error("stored workspace identity does not match the isolated corpus workspace")
            workspace_id = stored_workspace["id"]
            path_by_session = join_imported_sessions(
                manifest, indexed_root, payload, inspected["sessions"], workspace_id, indexed_counts)
            summary["grading"]["session_sources"] = path_by_session
            spans = surface_or_unavailable(payload, "spans_imported", "spansImported",
                                           surface="imported-span count")
            summary["import"] = {"seconds": round(elapsed, 3), "sessions": len(path_by_session),
                                 "spans": spans, "per_session_seconds": round(elapsed / max(1, len(path_by_session)), 3),
                                 "admission": surface_or_unavailable(
                                     payload, "evidence_admission", "evidenceAdmission",
                                     surface="evidence admission")}
            # Both connectors feed the same grader. Even the small default
            # run needs the actual span inventory to check proposal sources.
            code, evidence, seconds, _ = run_ee(
                ee, ["db", "inspect", "evidence_spans", "--workspace", workspace,
                     "--limit", str(manifest["total_records"] + 1), "--json"], env, workspace)
            event("evidence_inventory", exit=code, seconds=seconds, expected=spans)
            if code:
                raise Harness("evidence inspection failed", SUPPLY_UNKNOWN)
            inventory, supply = inspect_supply(evidence, stored_workspace, path_by_session,
                                               record_counts, equivalents, spans)
            if args.compare_recovery:
                source_digest = recovery_source_digest(evidence, spans, workspace)
            summary["grading"]["supply"] = {
                "spans": len(inventory), "inventory_sha256": recovery_digest(inventory_metadata(inventory)),
                "judgments_sha256": RETRIEVAL_DIGEST, "exit": code, "seconds": seconds,
                "admission": {stage: dict(collections.Counter(row[stage + "Eligibility"]
                              for row in inventory.values())) for stage in supply}}
            # Only the isolated run keeps the inspection rows. Excerpts and
            # source paths do not belong in aggregate evidence or events.
            if args.keep:
                witnesses = {"sessions": inspected["sessions"], "evidence": evidence}
                for name, witness in witnesses.items():
                    path = os.path.join(root, name + ".json")
                    with open(path, "x", encoding="utf-8") as stream:
                        json.dump(witness, stream, allow_nan=False)
                    summary["grading"]["supply"][name + "_sha256"] = file_sha256(path)
                del witnesses, witness
            del evidence

        def check_model(phase):
            expected = args.expect_fast_model_id
            if expected is None:
                return
            summary["embedding"]["expected_fast_model_id"] = expected
            code, status, seconds, err = run_ee(
                ee, ["index", "status", "--workspace", workspace, "--json"], env, workspace)
            measured_data("index status", code, status, err)
            check_index_receipt(status, seconds, workspace)
            summary["embedding"][phase] = checked_embedding(status, expected)

        check_model("before_retrieval")
        queries = [q for q in judgments["retrieval"] if args.queries == "all" or q["split"] == "evaluation"]
        recall5, distractor_hits, search_times = [], 0, []
        equivalent_recall5, equivalent_hit5, equivalent_distractors = [], [], 0
        scenario_hit5, on_scenario_items = [], 0
        scenario_of = {sess["path"]: sess["scenario"] for sess in manifest["sessions"]}
        pack_times, useful_tokens, total_tokens = [], 0, 0
        packed_items, packed_distractors, packed_relevant, on_topic_items = 0, 0, 0, 0
        pack_relevant_queries = 0
        per_query = []

        seen_receipts = set()

        def measure(name, command):
            argv = measurement_argv(command, workspace)
            code, payload, seconds, err = run_ee(ee, argv, env, workspace)
            measured_data(command[0], code, payload, err)
            check_measurement_receipt(command, payload, seconds, workspace, workspace_id, seen_receipts)
            if args.keep:
                samples[name] = dict(argv=argv, exit=code, seconds=seconds, payload=payload)
            return code, payload, seconds

        summary["grading"]["pack_tokens"] = args.pack_tokens
        first_use = {}
        if args.enforce_latency and not args.negative_control:
            first_use.update(process="fresh_cli_per_call", cache="first_then_repeat_no_eviction", units="seconds")
            first = queries[0]
            task = first["query"]
            useful = []
            for state in ("cold_seconds", "warm_seconds"):
                rc, pk, elapsed = measure("first_pack." + state, ["pack", task, "--max-tokens", str(args.pack_tokens)])
                items = measured_rows("pack", rc, pk, "")
                pack_token_counts(pk["data"], items, args.pack_tokens)
                # A useful first hit must not hide an unrelated later row.
                locations = observed_locations("pack", items, inventory, path_by_session, record_counts)
                useful.append(any(labels_hit(loc, equivalents) & set(first["relevant"]) for loc in locations))
                first_use[state] = elapsed
                first_use[state.removesuffix("_seconds") + "_path"] = first_pack_path(pk["data"])
            first_use["useful"] = all(useful)
            event("first_use", pack=first_use)
        for q in queries:
            search_code, sp, elapsed = measure("search." + q["id"], ["search", q["query"], "--limit", "10"])
            search_times.append(elapsed)
            hits = measured_rows("search", search_code, sp, "")
            if len(hits) > 10 or sp["data"].get("query") != q["query"]:
                raise Harness("search returned a different task or exceeded the measured window")
            hit_locs = observed_locations("search", hits, inventory, path_by_session, record_counts)
            original_hit_labels = [labels_hit(loc, originals) for loc in hit_locs]
            hit_labels = [labels_hit(loc, equivalents) for loc in hit_locs]
            original_top5 = set().union(*original_hit_labels[:5]) if original_hit_labels else set()
            top5 = set().union(*hit_labels[:5]) if hit_labels else set()
            relevant = set(q["relevant"])
            rr, ndcg = rank_quality_at_10(hit_labels, relevant)
            distractors = set(q["distractors"]) | {"distract_espresso", "distract_lunch"}
            recall5.append(len(original_top5 & relevant) / len(relevant))
            equivalent_recall5.append(len(top5 & relevant) / len(relevant))
            equivalent_hit5.append(bool(top5 & relevant))
            # Scenario membership remains a separate, deliberately broad metric.
            relevant_scenarios = {locators[label]["slug"] for label in relevant}
            scenario_hit5.append(any(loc is not None and scenario_of.get(loc[0]) in relevant_scenarios
                                     for loc in hit_locs[:5]))
            distractor_hits += len(original_top5 & set(q["distractors"]))
            equivalent_distractors += len(top5 & distractors)

            pack_code, pk, elapsed = measure("pack." + q["id"], ["pack", q["query"], "--max-tokens", str(args.pack_tokens)])
            pack_times.append(elapsed)
            items = measured_rows("pack", pack_code, pk, "")
            useful, used = pack_token_counts(pk["data"], items, args.pack_tokens)
            useful_tokens += useful
            total_tokens += used
            pack_locs = observed_locations("pack", items, inventory, path_by_session, record_counts)
            if args.expect_fast_model_id is not None and "embed_model_unavailable" in degraded_codes(
                    [sp.get("degraded"), pk.get("degraded")]):
                raise Harness(f"embedding unavailable during query {q['id']}", "embedding_identity_mismatch")
            relevant_paths = {locators[label]["path"] for label in relevant}
            q_items = []
            q_relevant = set()
            seen_locations = set()
            for item, loc in zip(items, pack_locs, strict=True):
                content = item.get("content") or ""
                ratio = scaffold_ratio(content)
                if loc is not None:
                    if loc in seen_locations:
                        identity_error("pack repeated the same exact evidence location")
                    seen_locations.add(loc)
                lab = labels_hit(loc, equivalents)
                relevant_labels = lab & relevant
                distractor_labels = lab & distractors
                packed_items += 1
                if loc is not None and loc[0] in relevant_paths:
                    on_topic_items += 1
                if loc is not None and scenario_of.get(loc[0]) in relevant_scenarios:
                    on_scenario_items += 1
                if distractor_labels:
                    packed_distractors += 1
                if relevant_labels:
                    packed_relevant += 1
                    q_relevant.update(relevant_labels)
                q_items.append({"labels": sorted(lab), "original_labels": sorted(labels_hit(loc, originals)),
                                "relevant_labels": sorted(relevant_labels), "locator": loc,
                                "classification": "distractor" if distractor_labels else "relevant" if relevant_labels
                                                  else "other_labeled" if lab else "unlabeled",
                                "scaffold": round(ratio, 3), "chars": len(content), "tokens": item["estimatedTokens"],
                                "preview": content[:120]})
            pack_relevant_queries += bool(q_relevant)
            per_query.append({"id": q["id"], "query": q["query"], "recall_at_5": recall5[-1],
                              "search_seconds": search_times[-1], "pack_seconds": pack_times[-1],
                              "split": q["split"], "reciprocal_rank_at_10": rr, "ndcg_at_10": ndcg,
                              "search_top_10_labels": [sorted(labels) for labels in hit_labels[:10]],
                              "equivalent_recall_at_5": equivalent_recall5[-1],
                              "relevant_labels": sorted(relevant), "distractor_labels": sorted(distractors),
                              "relevant_label_count": len(relevant),
                              "retrieved_relevant_label_count": len(top5 & relevant),
                              "pack_relevant_labels": sorted(q_relevant),
                              "search_top_original_labels": [sorted(labels) for labels in original_hit_labels[:5]],
                              "search_top_labels": [sorted(labels) for labels in hit_labels[:5]],
                              "search_top_locators": hit_locs[:5],
                              "pack_items": q_items, "pack_degraded": sorted(degraded_codes(pk.get("degraded", [])))})
            if inventory is not None:
                held_out = relevant_scenarios & REPLICATION_INCIDENTS
                if held_out and held_out != relevant_scenarios:
                    raise Harness("cross-partition incident", SUPPLY_UNKNOWN)
                per_query[-1]["concepts"] = {
                    "incident_split": "replication" if held_out else "development",
                    "search": concept_outcome(relevant, supply["search"], hit_labels[:5]),
                    "pack": concept_outcome(relevant, supply["pack"],
                                            [set(row["labels"]) for row in q_items]),
                }
                per_query[-1]["search_top_ids"] = [hit["docId"] for hit in hits[:5]]
                per_query[-1]["pack_evidence_ids"] = [item.get("evidenceSpanId") for item in items]
                if args.selection_replay:
                    per_query[-1]["replay"] = measure_replay(
                        ee, workspace, env, q, inventory, path_by_session, record_counts, equivalents,
                        relevant & supply["search"], distractors, items, root if args.keep else None)
            event("query", id=q["id"], search_seconds=search_times[-1], pack_seconds=pack_times[-1],
                  search_exit=search_code, pack_exit=pack_code, original_recall_at_5=recall5[-1],
                  equivalent_recall_at_5=equivalent_recall5[-1],
                  retrieved_relevant_labels=len(top5 & relevant), relevant_labels=len(relevant),
                  pack_relevant=bool(q_relevant), pack_items=len(items))

        check_model("after_retrieval")
        # ask: answered with a citation from a judged scenario, or abstained.
        ask_answered, ask_cited_relevant, ask_negative_abstained = 0, 0, 0
        for q, result in zip(queries, per_query, strict=True):
            _, ap, elapsed = measure("ask." + q["id"], ["ask", q["query"]])
            data = ap["data"]
            citations, citation_locs = observed_ask(
                ap, q["query"], inventory, path_by_session, record_counts, corpus)
            cited = [labels_hit(loc, equivalents) for loc in citation_locs]
            result["ask_seconds"] = elapsed
            if inventory is not None:
                result["concepts"]["citation"] = concept_outcome(
                    set(q["relevant"]), supply["pack"], [] if data["abstained"] else cited)
                result["concepts"]["abstained"] = data["abstained"]
                result["citation_locators"] = citation_locs
                result["citation_ids"] = [c.get("evidenceId") for c in citations]
            if not data["abstained"]:
                ask_answered += 1
                ask_cited_relevant += any(labels & set(q["relevant"]) for labels in cited)
        for index, query in enumerate(judgments["negative_queries"]):
            _, ap, _ = measure(f"negative.ask.{index}", ["ask", query])
            observed_ask(ap, query, inventory, path_by_session, record_counts, corpus)
            if ap["data"]["abstained"]:
                ask_negative_abstained += 1
        event("ask", answered=ask_answered, cited_relevant=ask_cited_relevant,
              negative_abstained=ask_negative_abstained)

        neg_flagged = 0
        for index, query in enumerate(judgments["negative_queries"]):
            code, sp, _ = measure(f"negative.search.{index}", ["search", query])
            hits = measured_rows("search", code, sp, "")
            if sp["data"].get("query") != query:
                raise Harness("negative search returned a different query")
            observed_locations("search", hits, inventory, path_by_session, record_counts)
            codes = degraded_codes([sp.get("degraded"), sp["data"].get("degraded")])
            if codes & {"weak_query_recall", "no_relevant_results", "weak_semantic_evidence", "low_recall_after_floor"} or not hits:
                neg_flagged += 1

        write_times, written = [], set()
        for index in range(3):
            _, wp, elapsed = measure(f"remember.{index}", ["remember", write_workload(index)])
            written.add(checked_write(wp["data"], index))
            write_times.append(elapsed)
        if len(written) != 3:
            raise Harness("write-cost samples did not create three distinct memories")
        event("write_cost", seconds=[round(t, 3) for t in write_times])

        learn = learn_metrics(measure, manifest, path_by_session, judgments, inventory)
        summary["learn"] = learn

        def med(xs):
            xs = sorted(xs)
            return round(xs[len(xs) // 2], 3) if xs else None

        m = summary["metrics"]
        if inventory is not None:
            m["eligible_concepts"] = concept_totals(per_query)
            summary["per_query"] = per_query
            if args.selection_replay:
                summary["selection_replay"] = replay_summary(per_query, scenario_of, locators, path_by_session)
            event("concepts", queries=len(per_query), spans=len(inventory),
                  inventory_sha256=summary["grading"]["supply"]["inventory_sha256"],
                  totals=m["eligible_concepts"])
            if any(not m["eligible_concepts"][stage][group]["tasks"]
                   for stage in ("search", "pack") for group in ("single", "multi")):
                raise Harness("no eligible controls for a required stratum", SUPPLY_UNKNOWN)
        # Keep threshold inputs at full precision. Display rounding must not turn
        # an over-budget query or an insufficient useful fraction into a pass.
        m["UTR"] = token_ratio(useful_tokens, total_tokens)
        m["TTFUC"] = {"pack_p50_seconds": sorted(pack_times)[len(pack_times) // 2] if pack_times else None,
                      "pack_max_seconds": round(max(pack_times), 3) if pack_times else None,
                      "target": "<= 2 s first and <= 0.4 s repeat", **first_use}
        m["search_latency"] = {"p50_seconds": med(search_times)}
        for metric, field in (("mrr_at_10", "reciprocal_rank_at_10"), ("ndcg_at_10", "ndcg_at_10")):
            m[metric] = {
                "mean": sum(row[field] for row in per_query) / len(per_query) if per_query else None,
                "queries": len(per_query), "split": args.queries,
                "gain": "one per rank introducing a distinct original or equivalent relevant concept",
            }
        m["recall_at_5"] = {"mean": round(sum(recall5) / len(recall5), 4) if recall5 else None,
                            "queries": len(recall5), "distractors_in_top5": distractor_hits,
                            "label_scope": "original_records_only", "status": "diagnostic"}
        m["equivalent_recall_at_5"] = {
            "mean": round(sum(equivalent_recall5) / len(equivalent_recall5), 4) if equivalent_recall5 else None,
            "queries": len(queries), "distractors_in_top5": equivalent_distractors,
            "definition": "mean fraction of distinct relevant concepts found in top five exact source spans",
        }
        m["equivalent_hit_at_5"] = {
            "value": round(sum(equivalent_hit5) / len(queries), 4) if queries else None,
            "definition": "queries with an exact original or seeded-equivalent relevant top-five span / queries",
        }
        m["FAR"] = {"value": round(packed_distractors / packed_items, 4) if packed_items else None,
                    "packed_items": packed_items, "distractor_items": packed_distractors,
                    "relevant_items": packed_relevant, "target": "<= 0.05"}
        m["pack_precision"] = {"value": round(on_topic_items / packed_items, 4) if packed_items else None,
                               "definition": "packed items from a session holding a judged-relevant record / packed items",
                               "items_per_pack": round(packed_items / max(1, len(queries)), 2)}
        m["scenario_hit_at_5"] = {"value": round(sum(scenario_hit5) / len(scenario_hit5), 4) if scenario_hit5 else None,
                                  "definition": "queries whose top 5 include a span from a judged scenario (or a seeded copy)"}
        m["pack_scenario_precision"] = {"value": round(on_scenario_items / packed_items, 4) if packed_items else None}
        m["pack_exact_precision"] = {
            "value": round(packed_relevant / packed_items, 4) if packed_items else None,
            "definition": "packed items containing exact judged original or seeded-equivalent records / packed items",
        }
        m["pack_query_coverage"] = {
            "value": round(pack_relevant_queries / len(queries), 4) if queries else None,
            "relevant_queries": pack_relevant_queries, "queries": len(queries),
        }
        m["negative_query_flag_rate"] = {"value": neg_flagged / len(judgments["negative_queries"])}
        m["ask"] = {"answered_rate": round(ask_answered / len(queries), 4) if queries else None,
                    "cited_relevant_rate": round(ask_cited_relevant / len(queries), 4) if queries else None,
                    "negative_abstain_rate": round(ask_negative_abstained / len(judgments["negative_queries"]), 4)}
        m["PAP"] = learn.get("PAP", {"status": "unavailable", "reason": "no proposals"})
        m["WCS"] = {"remember_p50_seconds": sorted(write_times)[1], "remember_seconds": write_times,
                    "corpus_records": manifest["total_records"]}
        summary["per_query"] = per_query
        problem = zero_guard(m, per_query, manifest["total_records"], len(queries))
        if problem:
            raise Harness(problem)
        if args.compare_recovery:
            summary["recovery"] = {}
            compare_recovery(ee, workspace, env, queries, summary["recovery"],
                             source_digest=source_digest,
                             path_by_session=path_by_session, record_counts=record_counts,
                             equivalents=equivalents, workers=args.recovery_workers)
            if mode == "enforce" and summary["recovery"]["divergent"]:
                raise Harness("recovered selection differs from source", "recovery_selection_drift")
            if mode == "enforce" and summary["recovery"]["search_divergent"]:
                raise Harness("recovered search differs from source", "recovery_search_drift")
        if args.enforce_latency and not args.negative_control:
            # Keep the positive edit control out of every retrieval, learning,
            # write-cost and recovery population.
            m["hooks"] = measure_hooks(measure, workspace, summary["import"]["spans"])
            event("hook_delivery", **{k: m["hooks"][k] for k in timing_commands()})
        if args.qualify_retention:
            def snapshot():
                state = retention_snapshot(workspace)
                if args.keep:
                    samples.setdefault("retention.index", []).append(state)
                return state

            m["retention"] = measure_retention(measure, snapshot)
            event("retention", writes=len(m["retention"]),
                  peak=max(row["retained"] for row in m["retention"]))
        if args.enforce_latency and not args.negative_control:
            # --explain-performance returns a trace in place of the delivered
            # result. Keep those extra calls out of all measured workloads.
            m["post_workload_profiles"] = read_profiles(measure, queries[0]["query"], args.pack_tokens)
            event("post_workload_profiles", **m["post_workload_profiles"])
        retain_measurements()
        if args.wcs_runs:
            m["WCS"].update(cross_scale_cost(summary, args.wcs_runs))
        if args.plausible_irrelevant_control:
            summary["metrics"] = apply_plausible_irrelevant_control(m)
            m = summary["metrics"]
            summary["plausible_irrelevant_control"] = True
        enforced = evaluate_enforced_metrics(
            m,
            manifest["total_records"],
            len(queries),
            enforce_latency=args.enforce_latency,
        )
        summary["enforced_checks"] = enforced
        if any(row["check"] == "real_corpus_latency" for row in enforced["failures"]):
            # Diagnosis comes after grading. A status failure must never mask
            # a measured budget miss or turn it into a harness failure.
            try:
                rc, status, _, _ = run_ee(ee, measurement_argv(["status"], workspace), env, workspace, timeout=15)
            except (Harness, ValueError, RecursionError):
                rc, status = 1, None
            if advisory := model_receipt_advisory(rc, status, workspace):
                summary["latency_advisory"] = advisory
                event("latency_advisory", **advisory)
        if args.real_cass:
            try:
                if (file_sha256(ee) != binary_hash
                        or file_sha256(args.real_cass) != args.cass_sha256.lower()
                        or file_sha256(__file__) != summary["grading"]["probe_sha256"]):
                    raise Harness("candidate, connector or probe changed during measurement", SUPPLY_UNKNOWN)
            except OSError:
                raise Harness("cannot recheck measured executables", SUPPLY_UNKNOWN) from None
    except Harness as error:
        summary["harness_error"] = str(error)
        # A late recovery or publication failure must leave earlier evidence
        # inspectable without turning the failed run into a usable receipt.
        try:
            retain_measurements()
        except Harness as retention_error:
            summary["measurement_error"] = str(retention_error)
        if error.code:
            summary["harness_error_code"] = error.code
        event("harness_error", error=str(error), code=error.code)
        sys.stderr.write("EE_REAL_CORPUS_RC=2\n")
        print(json.dumps(summary, indent=2))
        return 2
    finally:
        summary_path = os.path.join(out, "summary.json")
        with open(summary_path, "w") as fh:
            json.dump(summary, fh, indent=2)
        if not args.keep and not args.out:
            shutil.rmtree(root, ignore_errors=True)
    print(json.dumps(summary, indent=2))
    if mode == "enforce" and summary.get("enforced_checks", {}).get("failed_count", 0) > 0:
        for row in summary["enforced_checks"]["failures"]:
            sys.stderr.write(
                f"real-corpus-probe: FAIL check={row['check']} "
                f"observed={json.dumps(row['observed'])} "
                f"threshold={row['threshold']!r} artifact={summary_path}\n"
            )
        sys.stderr.write("EE_REAL_CORPUS_RC=1\n")
        return 1
    sys.stderr.write("EE_REAL_CORPUS_RC=0\n")
    return 0


def learn_metrics(measure, manifest, path_by_session, judgments, inventory):
    session_by_slug = {}
    core = {s["path"]: s["slug"] for s in manifest["sessions"] if s["core"]}
    for sid, path in path_by_session.items():
        if path in core:
            session_by_slug[core[path]] = sid
    # review_session_proposals reads search-admitted transcript spans. Several
    # proposals can share evidence, including a paired anti-pattern and rule.
    admitted = {sid: set() for sid in session_by_slug.values()}
    if admitted and inventory is None:
        raise Harness("missing review session evidence inventory", SUPPLY_UNKNOWN)
    if inventory is not None:
        for key, span in inventory.items():
            if (span["sessionId"] in admitted and span["producerKind"] == "cass_import"
                    and span["searchEligibility"] == "admitted"):
                admitted[span["sessionId"]].add(key)
    seen_candidates = set()
    accepted, total, polluted, arcs_with_accept = 0, 0, 0, 0
    detail = []
    for judgment in judgments["learn"]:
        sid = session_by_slug.get(judgment["arc"])
        if not sid:
            detail.append({"arc": judgment["arc"], "status": "session_not_imported"})
            continue
        _, payload, _ = measure("review." + judgment["arc"], ["review", "session", sid, "--propose"])
        data = payload["data"]
        texts = proposal_texts(data, sid, admitted[sid])
        for row in data["candidates"]:
            if row["candidateId"] in seen_candidates:
                raise Harness("proposal repeated across judged sessions")
            seen_candidates.add(row["candidateId"])
        arc_accept = False
        for text in texts:
            total += 1
            low = text.lower()
            bad = any(marker.lower() in low for marker in judgments["must_not_propose"])
            ok = (not bad) and any(all(p in low for p in phrases) for phrases in judgment["accept_any"])
            polluted += bad
            accepted += ok
            arc_accept |= ok
        arcs_with_accept += arc_accept
        detail.append({"arc": judgment["arc"], "proposals": len(texts), "accepted": arc_accept,
                       "samples": [t[:200] for t in texts[:4]]})
    result = {"detail": detail}
    if total:
        result["PAP"] = {"precision": accepted / total, "recall": arcs_with_accept / len(judgments["learn"]),
                         "proposals": total, "polluted": polluted, "accepted": accepted,
                         "accepted_arcs": arcs_with_accept, "judged_arcs": len(judgments["learn"])}
    else:
        result["PAP"] = {"status": "unavailable", "reason": "review session --propose produced no candidates"}
    return result


REDACTED_TEST_STATUS = "redacted"

ERROR_ENVELOPE_STUB = """#!/usr/bin/env python3
import json, sys
sys.stdout.write(json.dumps({"schema": "ee.error.v2", "status": "error", "error": {
    "code": "index_incompatible",
    "message": "index producer does not match the configured embedder",
    "repair": "ee index rebuild --workspace ."}}))
sys.exit(5)
"""

SILENT_STUB = """#!/usr/bin/env python3
import sys
sys.exit(7)
"""


def _write_stub(directory, name, body):
    path = os.path.join(directory, name)
    with open(path, "w") as handle:
        handle.write(body)
    os.chmod(path, 0o755)
    return path



def exact_record_self_test(scratch, arm, healthy_metrics):
    """Exercise the production identity and grading helpers with adversarial twins."""
    import copy

    corpus = os.path.join(scratch, "exact-records")
    repeated = os.path.join(scratch, "exact-records-repeat")
    manifest = generate.generate(corpus, "/work/ledger", 43, 4000)
    generate.generate(repeated, "/work/ledger", 43, 4000)
    arm("seeded metadata and transcripts are reproducible",
        generate.tree_digest(corpus) == generate.tree_digest(repeated))
    arm("4,009-record scale corpus retains all 1,485 exact locations",
        manifest["total_records"] == 4009
        and sum(map(len, manifest["label_instances"].values())) == 1485)
    arm("scaled corpus passes strict shape and identity validation", generate.validate(corpus) == [])
    with open(os.path.join(corpus, "judgments.json"), encoding="utf-8") as stream:
        judgments = json.load(stream)
    arm("reviewed retrieval roster and grades",
        hmac.compare_digest(recovery_digest(judgments["retrieval"]), RETRIEVAL_DIGEST))
    query = judgments["retrieval"][0]
    relevant = set(query["relevant"])
    label = sorted(relevant)[0]
    original = manifest["labels"][label]
    variant = next(loc for loc in manifest["label_instances"][label] if not loc["core"])
    originals = label_index({name: [loc] for name, loc in manifest["labels"].items()})
    equivalents = label_index(manifest["label_instances"])
    counts = {s["path"]: s["message_count"] for s in manifest["sessions"]}
    workspace_id = "wsp_00000000000000000000000001"
    session_paths = {f"sess_{index:026d}": s["path"]
                     for index, s in enumerate(manifest["sessions"], 1)}
    ids_by_path = {path: sid for sid, path in session_paths.items()}

    def inspection(rows):
        return {"schema": "ee.response.v2", "success": True, "data": {"command": "db inspect", "report": {
            "databasePath": "/work/ledger/.ee/ee.db",
            "table": "sessions", "exists": True, "error": None,
            "tableRowCount": len(rows), "returnedRowCount": len(rows),
            "rows": [{"values": row} for row in rows],
        }}}

    # A small explicit inventory makes coverage expectations independent of
    # how the scaled fixture happens to be admitted on a particular release.
    sid = "sess_00000000000000000000000001"
    indexed = {"a": [(1, "lesson"), (2, "diagnosis"), (3, "denied"), (4, "lesson")]}
    spans = []
    for line, status in enumerate(("admitted", "admitted", "quarantined", "admitted"), 1):
        digest = "blake3:" + str(line) * 64
        binding = dict(schema="ee.evidence.security_metadata.v1", producerKind="cass_import",
                       securityPolicyEpoch=1, canonicalProvenanceRevision=1, canonicalExcerptHash=digest,
                       searchEligibility=status, packEligibility=status)
        spans.append(dict(id=f"ev_{line:026d}", session_id=sid, workspace_id=workspace_id,
                          start_line=line, end_line=line, producer_kind="cass_import",
                          content_hash=digest, canonical_excerpt_hash=digest,
                          security_policy_epoch=1, canonical_provenance_revision=1,
                          search_eligibility=status, pack_eligibility=status, metadata_json=json.dumps(binding)))

    def inspect(rows):
        payload = inspection(rows)
        payload["data"]["report"]["table"] = "evidence_spans"
        store = dict(path=manifest["workspace"], id=workspace_id)
        return inspect_supply(payload, store, {sid: "a"}, {"a": 4}, indexed, 4)

    inventory, supply = inspect(spans)
    status = json.dumps({"secretRedactionStatus": "clean"})
    exported = dict(id="ev_a", startLine=1, metadataJson=status, secretRedactionStatus="clean")
    for cell in ("clean", "<redacted>"):
        sample = inspection([dict(id="ev_a", start_line=1, metadata_json=status, secret_redaction_status=cell)])
        sample["data"]["report"]["table"] = "evidence_spans"
        inspected = recovery_source_digest(sample, 1, manifest["workspace"])
        check_private_export({"ev_a": exported}, inspected)
        arm(f"private recovery matches source inspection with {cell} status", True)
    duplicate = '{"secretRedactionStatus":"redacted","secretRedactionStatus":"clean"}'
    sample = inspection([dict(id="ev_a", start_line=1, metadata_json=duplicate, secret_redaction_status="clean")])
    sample["data"]["report"]["table"] = "evidence_spans"
    try:
        recovery_source_digest(sample, 1, manifest["workspace"])
    except Harness as error:
        arm("reject conflicting redaction decisions in the inspected source", error.code == SUPPLY_UNKNOWN)
    else:
        arm("reject conflicting redaction decisions in the inspected source", False)
    for field, value in (("id", "ev_b"), ("startLine", True), ("secretRedactionStatus", REDACTED_TEST_STATUS),
                         ("metadataJson", None)):
        altered = dict(exported, **{field: value})
        try:
            check_private_export({altered["id"]: altered}, inspected)
        except Harness as error:
            arm(f"same-count private substitution rejected for {field}", error.code == "recovery_source_mismatch")
        else:
            arm(f"same-count private substitution rejected for {field}", False)
    admitted = {"lesson", "diagnosis"}
    arm("equivalent copies count once and withheld-only concepts stay excluded",
        len(inventory) == 4 and supply == {"search": admitted, "pack": admitted})
    arm("inspection is invariant to row order", inspect(spans[::-1]) == (inventory, supply))
    private = inspect([dict(row, excerpt="private") for row in spans])[0]
    arm("screened excerpts stay out of the metadata receipt",
        inventory_metadata(private) == inventory_metadata(inventory)
        and sum(row.get("excerpt") == "private" for row in private.values()) == 3)
    conflicting = '{"searchEligibility":"denied",' + spans[0]["metadata_json"][1:]
    for name, change in [
        ("absent page", spans[:-1]), ("duplicate", spans[:3] + spans[:1]),
        ("missing join", [dict(spans[0], session_id="other")] + spans[1:]),
        ("line shift", [dict(spans[0], start_line=2, end_line=2)] + spans[1:]),
        ("boolean revision", [dict(spans[0], canonical_provenance_revision=True)] + spans[1:]),
        ("changed revision", [dict(spans[0], canonical_provenance_revision=2)] + spans[1:]),
        ("changed hash", [dict(spans[0], content_hash=spans[1]["content_hash"])] + spans[1:]),
        ("changed decision", [dict(spans[0], pack_eligibility="denied")] + spans[1:]),
        ("duplicate admission decision", [dict(spans[0], metadata_json=conflicting)] + spans[1:]),
    ]:
        try:
            inspect(change)
        except Harness as error:
            arm(f"insufficient evidence on {name}", error.code == SUPPLY_UNKNOWN)
        else:
            arm(f"insufficient evidence on {name}", False)
    absent = concept_outcome({"denied"}, admitted, [])
    single = concept_outcome({"lesson"}, admitted, [{"lesson"}])
    crowded = concept_outcome(admitted, admitted, [{"lesson"}] * 5)
    both = concept_outcome(admitted, admitted, [labels_hit(("a", 1, 2), indexed)])
    arm("zero supply cannot be a complete answer", absent["complete"] is None
        and absent["excluded"] == ["denied"])
    arm("one inclusive span may cover two concepts", both["complete"] and both["repeat_slots"] == 0)
    arm("adjacent lines and lookalikes earn no credit",
        not concept_outcome(admitted, admitted, [labels_hit(("a", 3, 3), indexed), {"lessonX"}])["covered"])
    arm("empty positive retrieval is a miss", concept_outcome(admitted, admitted, [])["complete"] is False)
    arm("duplicate crowding remains visible", crowded["missing"] == ["diagnosis"]
        and crowded["repeat_slots"] == 4 and not crowded["complete"])
    public = dict(producer_kind="cass_import", span_kind="message", role="user",
                  security_policy_epoch="1", canonical_provenance_revision="1", screening_version="1",
                  search_eligibility="admitted", pack_eligibility="admitted", content_truncated=False,
                  instruction_risk="none", secret_redaction_status="clean", content="use v1.0.0")
    hits = [dict(docId=str(i), metadata=dict(public, session_id=str(i), content_hash=str(i)))
            for i in range(1, 7)]
    hits[-1]["metadata"]["content"] = "diagnosis"
    selected = replay_ranks(hits, "content")
    arm("distinct representative then original-order refill",
        selected == {"ranks": [1, 6, 2, 3, 4], "groups": [[1, 2, 3, 4, 5], [6]]})
    arm("short and empty candidate sets keep their actual size",
        replay_ranks([], "content")["ranks"] == [] and replay_ranks(hits[:2], "content")["ranks"] == [1, 2])
    summary_hit = {"docId": sid, "metadata": {}}
    arm("known session summary gets no line credit",
        observed_locations("search", [summary_hit], {}, session_paths, counts) == [None])
    for surface, item in (("search", {"docId": "sess_unknown"}), ("citation", summary_hit),
                          ("pack", {"memoryId": "mem_" + "0" * 26})):
        try:
            observed_locations(surface, [item], {}, session_paths, counts)
        except Harness:
            arm(f"reject unbound {surface} source even without labels", True)
        else:
            arm(f"reject unbound {surface} source even without labels", False)
    mixed = hits[:2] + [summary_hit] + hits[2:]
    arm("session summaries cannot gain evidence slots",
        replay_ranks(mixed, "content")["ranks"] == [1, 7, 3, 2, 4]
        and replay_ranks(hits[:5] + [summary_hit], "content")["ranks"] == [1, 2, 3, 4, 5])
    for mode in ("raw", "hash", "session"):
        arm(f"distinct {mode} keys preserve original ranks",
            replay_ranks(hits, mode)["ranks"] == [1, 2, 3, 4, 5])
    for field, value in (("content_truncated", True), ("secret_redaction_status", REDACTED_TEST_STATUS),
                         ("security_policy_epoch", "2"), ("canonical_provenance_revision", "2"),
                         ("pack_eligibility", "denied"), ("role", "assistant"), ("instruction_risk", "high"),
                         ("content", "use v1.0.1"), ("content", "avoid v1.0.0")):
        changed = dict(hits[1], metadata={**hits[1]["metadata"], field: value})
        arm(f"separate {field} witness {value}", replay_ranks(
            [hits[0], changed], "content")["groups"] == [[1], [2]])
    try:
        replay_ranks([dict(docId="denied", metadata=dict(public, search_eligibility="denied"))], "content")
    except Harness:
        arm("no authorization through equivalence", True)
    else:
        arm("no authorization through equivalence", False)
    replay = replay_selection(hits, [{"lesson"}] * 5 + [{"diagnosis"}], admitted, set(), {})
    arm("unavailable at five, displaced at depth twenty, recovered by grouping",
        replay["5"]["available"] == ["lesson"]
        and replay["20"]["arms"]["raw"]["displaced"] == ["diagnosis"]
        and replay["20"]["arms"]["content"]["gained"] == ["diagnosis"])
    arm("judgments cannot change chosen ranks",
        replay_selection(hits, [set()] * 6, admitted, set(), {})["20"]["arms"]["content"]["ranks"]
        == selected["ranks"])
    # Three genuinely different rankings. The native five has a versioned
    # lesson, the native forty has an off-incident session at rank one, and
    # the frozen fifty can recover the diagnosis without losing the lesson.
    direct = replay_selection(
        [summary_hit, hits[-1]], [set(), {"diagnosis", "noise"}], admitted, {"noise"}, {},
        baseline_request=(hits[:5], [{"lesson"}] * 5), depths=(40,))["40"]
    direct.update(ranked_ids=[sid, hits[-1]["docId"]], locators=[None, ("a", 2, 2)])
    native_arm = direct["arms"]["content"]
    arm("a direct request can lose coverage, add noise and drop a version",
        direct["baseline"]["covered"] == ["lesson"] and native_arm["gained"] == ["diagnosis"]
        and native_arm["lost"] == ["lesson"] and native_arm["distractors"] == 1
        and native_arm["version_mentions_lost"] == 1)
    request = {"id": "drift", "relevant_labels": ["lesson"],
               "concepts": {"incident_split": "development"},
               "replay": {"depths": replay, "native_40": direct,
                          "ranked_ids": [hit["docId"] for hit in hits],
                          "locators": [("a", 1, 1)] * len(hits),
                          "costs": {str(k): dict(seconds=1, bytes=10, fallback=None)
                                    for k in (5, 40, 50)}}}
    paired_report = replay_summary([request], {"a": "incident", "b": "other"},
                                   {"lesson": {"slug": "incident"}}, {sid: "b"})
    arm("native request drift cannot borrow ranks or citations from the frozen list",
        paired_report["native_40"]["baseline"]["different_prefix"] == ["drift"]
        and paired_report["native_40"]["content"]["lost"] == 1
        and paired_report["native_content_at_40"]["lost_required"] == ["drift"]
        and paired_report["native_content_at_40"]["new_off_incident"] == ["drift"]
        and paired_report["native_content_at_40"]["paired"]["development"]["mean"] == 0
        and not paired_report["content_at_40"]["lost_required"]
        and not paired_report["content_at_40"]["new_off_incident"]
        and paired_report["content_at_40"]["paired"]["development"]["mean"] == 1)
    arm("an empty native baseline is a real miss",
        replay_selection(hits[:1], [{"lesson"}], admitted, set(), {},
                         baseline_request=([], []), depths=(40,))["40"]["arms"]["content"]["gained"]
        == ["lesson"])
    arm("one incident cannot yield a confidence interval",
        incident_deltas({"a": [1] * 20})["interval95"] is None)
    comparison = incident_deltas({"a": [1] * 20, "b": [-1], "c": [0]})
    arm("copies do not outweigh a lost incident",
        comparison == incident_deltas({"b": [-1], "a": [1], "c": [0]})
        and comparison["mean"] == 0 and comparison["wins"] == comparison["losses"] == 1
        and comparison["interval95"][0] < 0 < comparison["interval95"][1])
    for status in ("expired", "revoked", "quarantined"):
        try:
            replay_ranks([hits[0], dict(docId="other", metadata=dict(public, search_eligibility=status))], "content")
        except Harness:
            arm(f"equivalent {status} evidence cannot join a group", True)
        else:
            arm(f"equivalent {status} evidence cannot join a group", False)
    for expected, multi in ((False, crowded), (True, both)):
        grouped = concept_totals([dict(concepts=dict(search=row, pack=row, citation=row))
                                  for row in (single, multi, absent)])
        metrics = dict(healthy_metrics, eligible_concepts=grouped, scenario_hit_at_5={"value": 1.0})
        checks = evaluate_enforced_metrics(metrics, 4, 3)["checks"]
        outcomes = {c["check"]: c["passed"] for c in checks}
        arm(f"scenario success with multi-concept completeness {expected}",
            outcomes["real_corpus_scenario_hit_at_5"]
            and outcomes["real_corpus_search_concept_completeness"] == expected
            and outcomes["real_corpus_pack_concept_completeness"] == expected)

    rows = [{"id": sid, "workspace_id": workspace_id,
             "cass_session_id": os.path.join(corpus, path),
             "source_path": os.path.join(corpus, path), "message_count": counts[path]}
            for sid, path in session_paths.items()]
    imported = {"success": True, "data": {"sessions": [
        {"sessionId": sid, "sourcePath": "[REDACTED_PATH]", "status": "imported",
         "messageCount": counts[path]} for sid, path in reversed(list(session_paths.items()))
    ]}}
    inspected = inspection(list(reversed(rows)))
    arm("reordered import and stored rows join by exact source identity",
        join_imported_sessions(manifest, corpus, imported, inspected, workspace_id) == session_paths)

    def refuses(name, operation):
        try:
            operation()
        except Harness as error:
            arm(name, error.code == IDENTITY_ERROR)
        else:
            arm(name, False)

    refuses("contradictory import response", lambda: join_imported_sessions(
        manifest, corpus, dict(imported, error=None), inspected, workspace_id))
    refuses("contradictory session inspection", lambda: join_imported_sessions(
        manifest, corpus, imported, dict(inspected, error={}), workspace_id))
    refuses("inspection from another store", lambda: inspection_rows(
        inspected, "sessions", len(rows), "/work/other"))
    refuses("wrong inspection command", lambda: inspection_rows(
        dict(inspected, data=dict(inspected["data"], command="status")), "sessions", len(rows), manifest["workspace"]))
    refuses("boolean inspection population", lambda: inspection_rows(
        sample, "evidence_spans", True, manifest["workspace"]))
    sample_path = manifest["sessions"][0]["path"]
    indexed_counts = {path: max(1, count - 1) for path, count in counts.items()}
    listing = {"sessions": [{"path": os.path.join(corpus, path), "message_count": count}
                            for path, count in indexed_counts.items()]}
    arm("real CASS message counts are independent of JSONL record positions",
        indexed_session_counts(listing, corpus, manifest) == indexed_counts)
    indexed_rows = [dict(row, message_count=indexed_counts[session_paths[row["id"]]]) for row in rows]
    indexed_import = copy.deepcopy(imported)
    for row in indexed_import["data"]["sessions"]:
        row["messageCount"] = indexed_counts[session_paths[row["sessionId"]]]
    arm("real CASS source paths still identify the exact generated records after import",
        join_imported_sessions(manifest, corpus, indexed_import, inspection(indexed_rows),
                               workspace_id, indexed_counts) == session_paths)
    refuses("changed message count between real CASS discovery and EE import is rejected",
            lambda: join_imported_sessions(manifest, corpus, imported, inspection(indexed_rows),
                                           workspace_id, indexed_counts))
    for problem, entries in (("incomplete", listing["sessions"][1:]),
                           ("duplicate", [*listing["sessions"][1:], listing["sessions"][1]]),
                           ("foreign source", [*listing["sessions"][1:],
                                               {"path": os.path.join("/other", sample_path),
                                                "message_count": 1}])):
        refuses(f"{problem} real CASS index is rejected",
                lambda: indexed_session_counts({"sessions": entries}, corpus, manifest))

    for name, mutate in (
            ("duplicate imported ID", lambda p: p["data"]["sessions"].__setitem__(0, p["data"]["sessions"][1])),
            ("unknown imported ID", lambda p: p["data"]["sessions"][0].__setitem__("sessionId", "sess_unknown")),
            ("missing imported session", lambda p: p["data"]["sessions"].pop()),
            ("refused imported session", lambda p: p["data"]["sessions"][0].__setitem__("status", "refused")),
    ):
        bad = copy.deepcopy(imported)
        mutate(bad)
        refuses(name + " is rejected", lambda: join_imported_sessions(
            manifest, corpus, bad, inspected, workspace_id))
    for name, key, value in (
            ("conflicting source path", "source_path", rows[1]["source_path"]),
            ("unknown corpus source", "cass_session_id", "/elsewhere/session.jsonl"),
            ("wrong workspace", "workspace_id", "other-workspace"),
            ("wrong source length", "message_count", 0),
            ("duplicate persisted ID", "id", rows[1]["id"]),
    ):
        bad_rows = copy.deepcopy(rows)
        bad_rows[0][key] = value
        refuses(name + " is rejected", lambda: join_imported_sessions(
            manifest, corpus, imported, inspection(bad_rows), workspace_id))

    def item(where):
        sid = ids_by_path[where["path"]]
        line = where["line"]
        return {"entityKind": "evidence_span", "evidenceSpanId": "ev_example",
                "sessionId": sid, "startLine": line, "endLine": line,
                "provenance": [{"uri": f"cass-session://{sid}#L{line}-{line}"}]}

    original_item = item(original)
    variant_item = item(variant)
    original_loc = locate(original_item, session_paths, counts)
    variant_loc = locate(variant_item, session_paths, counts)
    arm("original exact record retains original and equivalent credit",
        label in labels_hit(original_loc, originals) and label in labels_hit(original_loc, equivalents))
    arm("seeded exact equivalent receives credit without changing original-only recall",
        label in labels_hit(variant_loc, equivalents) and not labels_hit(variant_loc, originals))
    occupied = {line for line, _ in equivalents[variant["path"]]}
    noise_line = next(line for line in range(1, counts[variant["path"]] + 1) if line not in occupied)
    noise = item(dict(variant, line=noise_line))
    noise["content"] = json.dumps(original_item)
    noise_loc = locate(noise, session_paths, counts)
    arm("adjacent unlabeled same-scenario noise earns no exact credit, even with a quoted source ID",
        noise_loc[0] == variant_loc[0] and labels_hit(noise_loc, equivalents) == set())
    distractor = manifest["label_instances"]["distract_espresso"][-1]
    distractor_labels = labels_hit(locate(item(distractor), session_paths, counts), equivalents)
    arm("seeded distractors remain graded negatives",
        "distract_espresso" in distractor_labels and not distractor_labels & relevant)
    arm("memory content cannot impersonate a typed evidence source",
        locate({"entityKind": "memory", "content": json.dumps(original_item)}, session_paths, counts) is None)

    sid = variant_item["sessionId"]
    line = variant["line"]
    search_item = {"docId": "ev_example", "metadata": {
        "session_id": sid, "start_line": str(line), "end_line": str(line),
        "provenance_uri": f"cass-session://{sid}#L{line}-{line}",
    }}
    arm("search string metadata resolves the same source as typed pack fields",
        locate(search_item, session_paths, counts) == variant_loc)
    citation = {"entityKind": "evidence_span", "evidenceId": "ev_example",
                "provenanceUri": f"cass-session://{sid}#L{line}-{line}",
                "span": {"byteStart": 0, "byteEnd": 700}}
    arm("ask citation byte offsets are never treated as transcript lines",
        locate(citation, session_paths, counts) == variant_loc)
    for name, bad in (
            ("conflicting URI and typed line", dict(variant_item, startLine=line + 1)),
            ("conflicting URI and session", dict(variant_item, sessionId=original_item["sessionId"])),
            ("missing provenance", {"entityKind": "evidence_span", "content": json.dumps(variant_item)}),
            ("boolean line number", dict(variant_item, startLine=True)),
            ("malformed canonical URI", dict(variant_item, provenance=[{"uri": f"cass-session://{sid}#L0-2"}])),
            ("unknown typed session", {"entityKind": "evidence_span", "sessionId": "sess_unknown",
                                       "startLine": 1, "endLine": 1}),
            ("range outside the transcript", {"entityKind": "evidence_span", "sessionId": sid,
                                               "startLine": 1, "endLine": counts[variant["path"]] + 1}),
            ("reversed transcript range", {"entityKind": "evidence_span", "sessionId": sid,
                                           "startLine": 2, "endLine": 1}),
    ):
        refuses(name + " is rejected", lambda: locate(bad, session_paths, counts))

    duplicated = copy.deepcopy(healthy_metrics)
    duplicated["FAR"]["relevant_items"] = 2000
    duplicated["pack_exact_precision"] = {"value": 1.0}
    duplicated["pack_query_coverage"] = {"value": 0.025, "relevant_queries": 1, "queries": 40}
    result = evaluate_enforced_metrics(duplicated, 4009, 40)
    arm("2,000 relevant copies from one task cannot compensate for 39 missed tasks",
        any(f["check"] == "real_corpus_pack_relevance_survival" for f in result["failures"]))
    adjacent = copy.deepcopy(healthy_metrics)
    adjacent["pack_scenario_precision"] = {"value": 1.0}
    adjacent["pack_exact_precision"] = {"value": 0.0}
    adjacent["pack_query_coverage"] = {"value": 0.0, "relevant_queries": 0, "queries": 40}
    result = evaluate_enforced_metrics(adjacent, 4009, 40)
    arm("perfect scenario membership cannot conceal exact-record retrieval misses",
        any(f["check"] == "real_corpus_pack_relevance_survival" for f in result["failures"]))
    bad_distractors = copy.deepcopy(healthy_metrics)
    bad_distractors["equivalent_recall_at_5"]["distractors_in_top5"] = 1
    result = evaluate_enforced_metrics(bad_distractors, 4009, 40)
    arm("a seeded distractor fails even when original-only top-five distractors are zero",
        any(f["check"] == "real_corpus_top5_no_distractors" for f in result["failures"]))


def self_test(ee=None, keep=False):
    """Validate the probe against the three defects it shipped with, both ways.

    Every arm has a twin that must FAIL, because a control nobody saw fail is
    decoration: the symlink assertion is checked against a planted symlink, the
    diagnostic against a binary that prints nothing, and the fail-closed guard
    against healthy metrics. Every arm above the END-TO-END block needs no `ee`
    (no count is named here: one went stale the first time an arm was added);
    pass --ee to add the end-to-end positive and negative controls.
    """
    failures = []
    checked = 0

    def arm(label, ok):
        nonlocal checked
        checked += 1
        print(f"  {'ok  ' if ok else 'FAIL'}  {label}")
        if not ok:
            failures.append(label)

    scratch = allocate_physical_root(prefix="ee-probe-selftest-")
    try:
        print("RECOVERY arms:")
        digest = "blake3:" + "1" * 64
        # Independent b3sum vector for ev_a with distinct little-endian u32 values.
        revision = "blake3:ff3a8f87a049b19c088dbf3630fc0b2f4780761e2357303a1a432e16efa70e24"
        arm("evidence revision matches b3sum", evidence_revision("ev_a", digest, 3, 7) == revision)
        message = "café " * 26 + "[REDACTED:high_entropy_secret]"
        excerpt = json.dumps(dict(type="user", message=dict(role="user", content=message)))
        digest = excerpt_hash(excerpt)
        revision = evidence_revision("ev_a", digest, 3, 7)
        original = dict(producerKind="cass_import", contentHash=digest,
                        spanKind="message", instructionRisk="none", screeningVersion=1,
                        role="user", cassSpanId=digest, upstreamRefHash=digest,
                        canonicalExcerptHash=digest, canonicalProvenanceRevision=3,
                        securityPolicyEpoch=7, sessionId="test", startLine=1, endLine=1,
                        workspaceId="test", secretRedactionStatus="clean", redactionClassesJson="[]",
                        excerpt=excerpt, searchEligibility="admitted", packEligibility="admitted")
        quarantined = dict(original, searchEligibility="quarantined", packEligibility="quarantined")
        exported = dict(original, id="ev_a")
        backup_id = "bk_" + "0" * 26
        for name in ("direct", "two-chunks", "duplicate", "linked", "foreign", "wrong-owner", "wrong-index",
                     "wrong-role", "wrong-size", "extra-chunk", "duplicate-asset", "changed-chunk",
                     "missing-receipt", "empty-receipt", "duplicate-receipt", "receipt-path", "receipt-size",
                     "receipt-boolean", "receipt-hash", "receipt-role", "receipt-time",
                     "changed-manifest", "wrong-inventory", "wrong-workspace", "wrong-redaction",
                     "unknown-inventory", "wrong-basis", "wrong-scope", "missing-table", "repeated-table",
                     "false-count", "boolean-count", "uncovered-table", "positive-gap", "boolean-gap",
                     "invalid-source-total", "increased-admission", "private-reduction", "minimal-reduction"):
            root = pathlib.Path(scratch) / name
            backup_dir = root / ".ee/backups" / backup_id
            directory = backup_dir / "derived/cass"
            directory.mkdir(parents=True)
            file = directory / "evidence-spans-0000.json"
            row = dict(exported, workspaceId="other") if name == "wrong-owner" else exported
            reduced = name in ("private-reduction", "minimal-reduction")
            if reduced:
                row = dict(row, searchEligibility="denied")
            chunk = json.dumps(dict(schema="ee.backup.derived.cass_evidence_spans.v1",
                                    chunkIndex=False if name == "wrong-index" else 0, evidenceSpans=[row]))
            if name == "duplicate":
                chunk = '{"evidenceSpans":[],' + chunk[1:]
            if name == "linked":
                file.symlink_to(pathlib.Path(scratch) / "direct/.ee/backups" / backup_id / "derived/cass" / file.name)
            else:
                # Preserve size, excerpt hash and admission counts in the substitution control.
                file.write_bytes((chunk.replace("ev_a", "ev_b") if name == "changed-chunk" else chunk).encode())
            asset = dict(path="derived/cass/" + file.name, hash=excerpt_hash(chunk),
                         captured_at="2026-05-21T00:00:00Z",
                         byte_size=1 if name == "wrong-size" else len(chunk.encode()),
                         kind="cass_sessions" if name == "wrong-role" else "cass_evidence_spans")
            assets = [asset, asset] if name == "duplicate-asset" else [asset]
            expected = {"ev_a": row}
            if name in ("two-chunks", "extra-chunk"):
                expected["ev_b"] = dict(exported, id="ev_b")
                second = json.dumps(dict(schema="ee.backup.derived.cass_evidence_spans.v1", chunkIndex=1,
                                         evidenceSpans=[expected["ev_b"]]))
                (directory / "evidence-spans-0001.json").write_bytes(second.encode())
                if name == "two-chunks":
                    assets.append(dict(asset, path="derived/cass/evidence-spans-0001.json",
                                       byte_size=len(second.encode()), hash=excerpt_hash(second)))
            n = len(expected)
            counts = dict(admitted=n, denied=0, quarantined=0)
            withheld = dict(admitted=0, denied=n, quarantined=0)
            table = dict(table="evidence_spans", disposition="export_restore_required",
                         coverage="derived_artifact_restore", schemaCovered=True,
                         snapshotCovered=name != "uncovered-table", rowCount=n)
            if name == "false-count":
                table["rowCount"] = n + 1
            if name == "boolean-count":
                table["rowCount"] = True
            coverage = dict(schema="ee.backup.recovery_inventory.v2", rowCountBasis="source_snapshot",
                            requiredRowScope="selected_workspace_and_shared_history",
                            snapshotCoverageComplete=True, schemaCoverageComplete=True,
                            uncoveredRequiredTableCount=0, uncoveredRequiredRowCount=0, unclassifiedTableCount=0,
                            tables=[table], evidenceAdmission=dict(
                                sourceSearch=withheld if name == "increased-admission" else counts,
                                sourcePack=dict(counts, denied=1) if name == "invalid-source-total" else counts,
                                exportedSearch=withheld if reduced else counts, exportedPack=counts))
            for case, field, value in (
                ("unknown-inventory", "schema", "unknown"), ("wrong-basis", "rowCountBasis", "estimate"),
                ("wrong-scope", "requiredRowScope", "other"), ("missing-table", "tables", []),
                ("repeated-table", "tables", [table, table]), ("positive-gap", "uncoveredRequiredRowCount", 1),
                ("boolean-gap", "unclassifiedTableCount", False),
            ):
                if name == case:
                    coverage[field] = value
            level = "minimal" if name in ("minimal-reduction", "increased-admission") else "none"
            manifest = json.dumps(dict(
                schema="ee.backup.manifest.v2", backupId=backup_id, databasePath=str(root / ".ee/ee.db"),
                workspace=dict(id="test", path=str(root)), redactionLevel=level, recoveryInventory=coverage,
                derived=assets))
            manifest_path = backup_dir / "manifest.json"
            manifest_path.write_bytes(manifest.encode())
            backup = dict(schema="ee.backup.create.v1", command="backup create", backupId=backup_id,
                          dryRun=False, workspacePath=str(root), databasePath=str(root / ".ee/ee.db"),
                          workspaceId="other" if name == "wrong-workspace" else "test",
                          redactionLevel="minimal" if name == "wrong-redaction" else level,
                          manifestHash=digest if name == "changed-manifest" else excerpt_hash(manifest),
                          manifestPath=str(manifest_path), backupPath=str(backup_dir),
                          recoveryInventory=dict(coverage, extra=1) if name == "wrong-inventory" else coverage)
            # Reverse the receipt order to prove identity is by path, not position.
            reported = [dict(path=a["path"], kind=a["kind"], hash=a["hash"],
                             byteSize=a["byte_size"], capturedAt=a["captured_at"]) for a in reversed(assets)]
            if name != "missing-receipt":
                backup["derived"] = [] if name == "empty-receipt" else reported
            if name == "duplicate-receipt":
                reported.append(reported[0])
            for case, field, value in (
                ("receipt-path", "path", "derived/cass/evidence-spans-0001.json"),
                ("receipt-size", "byteSize", len(chunk.encode()) + 1), ("receipt-boolean", "byteSize", True),
                ("receipt-hash", "hash", digest), ("receipt-role", "kind", "cass_sessions"),
                ("receipt-time", "capturedAt", "2026-05-22T00:00:00Z"),
            ):
                if name == case:
                    reported[0][field] = value
            valid = name in ("direct", "two-chunks", "minimal-reduction")
            try:
                rows = recovery_spans(backup, root if name != "foreign" else pathlib.Path(scratch) / "direct")
            except Harness:
                arm(f"recovery evidence chunk {name}", not valid)
            else:
                arm(f"recovery evidence chunk {name}", valid and rows == expected)
        denied = {
            **original, "searchEligibility": "denied", "packEligibility": "denied",
            "canonicalProvenanceRevision": 0, "securityPolicyEpoch": 0, "canonicalExcerptHash": None,
            "contentHash": "blake3:db61c706cc500ef2926e216c35f4eaa1bf03b4421260ddb20d7bc07958b052dc",
            "excerpt": "[REDACTED]", "secretRedactionStatus": REDACTED_TEST_STATUS,
            "redactionClassesJson": '["backup_redaction"]',
        }
        failure = {"error": {"code": "storage", "message":
                   "private text lifecycle deadline elapsed after 35832ms (budget 30000ms)"}}
        receipt, data = recovery_observation("source.pack.q10.1", 3, failure, 58.75)
        arm("pin timing retained without error message",
            data is None and receipt == {"phase": "source.pack.q10.1", "exit": 3, "status": None,
                                          "seconds": 58.75, "error_code": "storage",
                                          "pin_age_ms": 35832, "pin_budget_ms": 30000})
        for rc, payload in [(0, None), (0, {"error": {"code": "private/path"}}),
                            (0, {"success": True, "error": {}, "data": {"status": "success"}}),
                            (3, {"success": True, "data": {"status": ["private text"]}})]:
            receipt, data = recovery_observation("test", rc, payload, 1.2)
            arm("failed command keeps only safe diagnostic fields",
                data is None and receipt["error_code"] == "unknown" and "private" not in json.dumps(receipt))
        response = dict(success=True, data={"status": "degraded"})
        receipt, data = recovery_observation("verify", 0, response, 1.2)
        arm("a missing recovery envelope cannot prove success",
            data is None and receipt["error_code"] == "recovery_envelope_mismatch")
        receipt, data = recovery_observation("verify", 0, dict(response, schema="ee.response.v2"), 1.2)
        arm("degraded success remains visible", receipt["status"] == "degraded" and data == {"status": "degraded"})
        # Two real CLI observations one millisecond apart had identical selections.
        clock = recovery_pack_clock("2026-12-14T03:34:08.609+00:00")
        reference = "blake3:b058869133a1f62a7e38dab54a43077ec3ef20f1cce9f86e915004e452e72496"
        arm("explicit v7 clock matches the CLI", clock == dict(recency_minute=29953654, reference_time=reference))
        snapshot = dict(inputSchema="ee.pack.hash_input.v7", components=dict(referenceTime=reference))
        request = dict(candidatePool=96, maxTokens=1600, query="task", recencyReferenceUnixMinute=29953654)
        limits = dict(command="pack", request=request, pack=dict(
            schema="ee.pack.v2", query="task", snapshotIdentity=snapshot,
            budget=dict(maxTokens=1600, usedTokens=130), selectionAudit=dict(budgetUsed=130)))
        profile = dict(activeProfile="workstation", source="workspace_config")
        search_data = dict(command="search", errors=[], status="success", profileRuntime=profile, query="task",
                           resultCount=1, results=[dict(docId="ev_a", score=1, relevanceScore=1)])

        def observation(phase, payload):
            body = dict(schema="ee.response.v2", success=True, data=payload)
            return recovery_observation(phase, 0, body, 1.0, clock=clock, query="task")

        for phase, payload, expected in (
            ("source.pack.q00.1", limits, dict(candidate_pool=96, pack_tokens=1600, **clock)),
            ("minimal.search.q00", search_data, dict(operating_profile="workstation", profile_source="workspace_config")),
        ):
            observed, data = observation(phase, payload)
            arm(f"record actual limits for {phase}", data is payload and expected.items() <= observed.items())
        for label, payload in (
            ("command", dict(limits, command="context")),
            ("pack schema", dict(limits, pack=dict(limits["pack"], schema="ee.pack.v1"))),
        ):
            observed, data = observation("source.pack.q00.1", payload)
            arm(f"reject recovery {label}", data is None and observed["error_code"] == "recovery_envelope_mismatch")
        for label, payload in (
            ("portable cap", dict(limits, request=dict(request, candidatePool=48))),
            ("float pool", dict(limits, request=dict(request, candidatePool=96.0))),
            ("token request", dict(limits, request=dict(request, maxTokens=800))),
            ("budget", dict(limits, pack=dict(limits["pack"], budget=dict(maxTokens=800, usedTokens=130)))),
            ("audit", dict(limits, pack=dict(limits["pack"], selectionAudit=dict(budgetUsed=131)))),
            ("missing request", dict(limits, request=None)),
        ):
            observed, data = observation("minimal.pack.q00.2", payload)
            arm(f"reject inconsistent {label}", data is None and observed["error_code"] == "recovery_pack_limits_mismatch")
        later = "blake3:f8a4ed7aa2d5ca892eab359368ba9c4f784b0520989624c264ba622fe6143c6e"
        for label, payload in (
            ("wrong minute", dict(limits, request=dict(request, recencyReferenceUnixMinute=29953655))),
            ("float minute", dict(limits, request=dict(request, recencyReferenceUnixMinute=29953654.0))),
            ("absent snapshot", dict(limits, pack=dict(limits["pack"], snapshotIdentity=None))),
            ("wrong schema", dict(limits, pack=dict(limits["pack"], snapshotIdentity=dict(snapshot, inputSchema=None)))),
            ("same minute, different instant", dict(limits, pack=dict(limits["pack"], snapshotIdentity=dict(
                snapshot, components=dict(referenceTime=later))))),
        ):
            observed, data = observation("source.pack.q00.1", payload)
            arm(f"reject {label}", data is None and observed["error_code"] == "recovery_pack_clock_mismatch")
        for phase, payload in (
            ("none.pack.q00.1", dict(limits, request=dict(request, query="other"))),
            ("minimal.pack.q00.2", dict(limits, pack=dict(limits["pack"], query="other"))),
            ("source.search.q00", dict(search_data, query="other")),
        ):
            observed, data = observation(phase, payload)
            arm(f"reject wrong query for {phase}", data is None and observed["error_code"] == "recovery_query_mismatch"
                and "other" not in json.dumps(observed))
        for runtime in (None, dict(profile, source="host_probe"), dict(profile, activeProfile="portable")):
            observed, data = observation("none.search.q00", dict(search_data, profileRuntime=runtime))
            arm("reject unpinned recovery search", data is None and observed["error_code"] == "recovery_profile_mismatch")
        empty = dict(search_data, status="no_results", results=[], resultCount=0)
        observed, data = observation("source.search.q28", empty)
        arm("a complete negative search remains comparable", data is empty and observed["status"] == "no_results")
        for label, invalid in (
            ("hits despite no_results", dict(search_data, status="no_results")),
            ("success without results", dict(empty, status="success")),
            ("boolean count", dict(empty, resultCount=False)),
            ("index failure", dict(empty, status="index_error")),
            ("failed retrieval", dict(empty, errors=["index_error"])),
            ("search unavailable", dict(empty, degraded=[dict(code="search_unavailable")])),
        ):
            observed, data = observation("source.search.q28", invalid)
            arm("reject " + label, data is None and observed["error_code"] == "recovery_search_outcome_mismatch")
        before = {"a": original, "b": quarantined}
        arm("unchanged restored inventory", not any(recovery_diff(before, before).values()))
        delta = recovery_diff(before, {"a": denied, "b": denied})
        arm("both admission classes become explicitly denied",
            delta["changed_revisions"] == 2 and delta["unexplained_transitions"] == 0
            and len(delta["transitions"]) == 4)
        arm("silent policy promotion rejected",
            recovery_diff({"a": denied}, {"a": original})["unexplained_transitions"] == 2)
        arm("unchanged counts do not excuse missing identities",
            recovery_diff(before, {"a": original, "c": quarantined})["missing"] == 1)
        arm("version change with unchanged identity",
            recovery_diff(before, dict(before, a=dict(original, excerpt="use version 2")))["changed_revisions"] == 1)
        arm("denial without explicit policy marker",
            recovery_diff({"a": original}, {"a": dict(denied, redactionClassesJson="[]")})[
                "unexplained_transitions"] == 2)
        for field, value in (("workspaceId", "other"), ("sessionId", "other"),
                             ("startLine", 7), ("startLine", True), ("role", "assistant"),
                             ("cassSpanId", "other"), ("upstreamRefHash", None),
                             ("contentHash", "blake3:" + "a" * 64),
                             ("canonicalProvenanceRevision", False),
                             ("securityPolicyEpoch", False), ("securityPolicyEpoch", 2)):
            tampered = recovery_diff({"a": original}, {"a": dict(denied, **{field: value})})
            arm(f"redaction does not explain a changed {field}",
                tampered["unexpected_revisions"] == 1 and tampered["unexplained_transitions"] == 2)
        other = dict(denied, excerpt="different", contentHash=excerpt_hash("different"))
        arm("matching digest cannot justify substituted text",
            recovery_diff({"a": original}, {"a": other})["unexpected_revisions"] == 1)
        arm("boolean and numeric values cannot describe the same restored span",
            recovery_diff({"a": original}, {"a": dict(original, startLine=True)})["unexpected_revisions"] == 1)
        arm("unrelated revision with stable admission refused",
            recovery_diff(before, dict(before, a=dict(original, securityPolicyEpoch=2)))[
                "unexpected_revisions"] == 1)
        citation = dict(scheme="cass-session", uri="cass-session://test#L1-1", locator="L1-1",
                        label="cass-session test#L1-1", note="Imported CASS transcript span ev_a lines 1-1")
        packed = dict(evidenceSpanId="ev_a", sessionId="test", startLine=1, endLine=1,
                      entityKind="evidence_span", entityRevision=revision, provenance=[citation], sourceIndex=1,
                      content="user: " + message)
        rendered = dict(packed, rank=1, section="evidence", estimatedTokens=8,
                        content="user: literal ```\n", why="compare <versions>",
                        scores=dict(relevance=1, utility=1),
                        trust={"class": "cass_evidence", "subclass": "imported_transcript_excerpt",
                               "posture": "advisory"})
        passage = ("### 1. ev_a (8 tokens)\n\n"
                   "````\nuser: literal ```\n````\n\n"
                   "**Why:** compare &lt;versions&gt;\n\n"
                   "**Trust:** `cass_evidence` / `advisory`\n\n"
                   "**Provenance:**\n- `cass-session://test#L1-1` (cass-session)\n\n")
        markdown = ("# Context Pack: compare\n\n## Evidence\n\n" + passage
                    + f"---\n\n<!-- pack.hash: {digest} -->\n<!-- pack.schema: ee.response.v2 -->\n")

        def pack_response(pack, *, schema="ee.response.v2", command="pack", packed="compare", version="ee.pack.v2"):
            return dict(schema=schema, success=True, data=dict(
                command=command, request=dict(query="compare"), pack=dict(pack, query=packed, schema=version)))

        def measure_rendered(text, item, **changes):
            pack = dict(text=text, hash=digest, items=[item], skipped=[], skippedTotal=0,
                        provenanceFooter=dict(memoryCount=0, evidenceCount=1, sourceCount=1, schemes=["cass-session"]),
                        selectionAudit=dict(selectedCount=1, candidateCount=1, omittedCount=0))
            return measured_rows("pack", 0, pack_response(pack, **changes), "")

        arm("measure rendered passage with fenced text and escaped explanation",
            measure_rendered(markdown, rendered) == [rendered])
        # Keep the Markdown and aggregate counts correct. Only the structured
        # citation disagrees, even without a recovery inventory to consult.
        for field, value in (("uri", "cass-session://other#L1-1"), ("locator", "L1-2"),
                             ("label", "cass-session other#L1-1"),
                             ("note", "Imported CASS transcript span ev_b lines 1-1")):
            altered = dict(rendered, provenance=[dict(citation, **{field: value})])
            try:
                measure_rendered(markdown, altered)
            except Harness:
                arm("reject contradictory structured citation " + field, True)
            else:
                arm("reject contradictory structured citation " + field, False)
        for field, value in (("schema", "ee.response.v1"), ("command", "context"),
                             ("version", "ee.pack.v1"), ("packed", "different task")):
            try:
                measure_rendered(markdown, rendered, **{field: value})
            except Harness:
                arm(f"reject inconsistent measured pack {field}", True)
            else:
                arm(f"reject inconsistent measured pack {field}", False)
        punctuated = dict(rendered, why=r"matched '[v] `cargo` C:\path ![x] foo_bar *ok* ~~old~~ & <new>'")
        explanation = r"matched '\[v\] \`cargo\` C:\\path \!\[x\] foo_bar \*ok\* \~\~old\~\~ &amp; &lt;new&gt;'"
        escaped = markdown.replace("compare &lt;versions&gt;", explanation)
        arm("measure Markdown punctuation in the matched task",
            measure_rendered(escaped, punctuated) == [punctuated])
        arm("escape headings, lists and rules in multiline explanations",
            markdown_explanation("# title\r\n1. test\n 2) item\n+ add\n---\n===\n-end") ==
            "\\# title\n1\\. test\n 2\\) item\n\\+ add\n\\---\n\\===\n-end")
        quoted = "````\n## Evidence\n\n```md\n~~~\n  ## Evidence ##\n```\n````\n\n"
        arm("ignore quoted evidence headings in an earlier fenced body",
            measure_rendered(markdown.replace("## Evidence", quoted + "## Evidence"), rendered) == [rendered])
        for label, text, item in (
            ("missing", None, rendered),
            ("passage echoed outside the section", passage + markdown.replace("literal", "changed"), rendered),
            ("missing Markdown escape", escaped.replace(r"\[v", "[v"), punctuated),
            ("spurious Markdown escape", escaped.replace("foo_bar", r"foo\_bar"), punctuated),
            ("heading only inside code", markdown.replace("## Evidence", "`````\n## Evidence")
             .replace("---\n", "---\n`````\n"), rendered),
            ("heading inside tilde fence", markdown.replace("## Evidence", "~~~md\n## Evidence")
             .replace("---\n", "---\n~~~\n"), rendered),
            ("heading inside annotated fence", markdown.replace("## Evidence", "`````md\n## Evidence")
             .replace("---\n", "---\n````` \n"), rendered),
            ("heading inside indented fence", markdown.replace("## Evidence", "  `````\n## Evidence")
             .replace("---\n", "---\n  `````\n"), rendered),
            ("noncanonical closing fence", markdown.replace("````\n\n**Why", "`````\n\n**Why"), rendered),
            ("second heading with closing hashes", markdown.replace("---\n", "---\n  ## Evidence ##\n"), rendered),
            ("second heading with whitespace", markdown.replace("---\n", "---\n## Evidence \n"), rendered),
            ("malformed second heading", markdown.replace("---\n", "---\n## Evidence\nchanged\n"), rendered),
            ("unclosed fence", markdown.replace("---\n", "---\n```\n"), rendered),
            ("short fence", markdown.replace("````", "```"), rendered),
            ("rank", markdown.replace("1. ev_a", "2. ev_a"), rendered),
            ("identity", markdown.replace("ev_a", "ev_b"), rendered),
            ("citation", markdown.replace("#L1-1", "#L1-2"), rendered),
            ("extra passage", markdown.replace(passage, passage * 2), rendered),
            ("extra section", markdown.replace("---\n", "---\n## Evidence\n\n" + passage), rendered),
            ("footer", markdown.replace(digest, "blake3:" + "0" * 64), rendered),
            ("section", markdown, dict(rendered, section="core")),
            ("trust", markdown, dict(rendered, trust=dict(rendered["trust"], posture="trusted"))),
        ):
            try:
                measure_rendered(text, item)
            except Harness:
                arm("reject rendered pack " + label, True)
            else:
                arm("reject rendered pack " + label, False)
        for label, source, text in (
            ("substitution past preview", original, packed["content"][:-1] + "!"),
            ("missing role", original, message),
            ("absent excerpt", dict(original, excerpt=None), packed["content"]),
            ("invalid Unicode", dict(original, excerpt="\ud800"), packed["content"]),
            ("changed excerpt with identical projection", dict(original, excerpt=excerpt + " "), packed["content"]),
        ):
            try:
                check_recovered_evidence({"ev_a": source}, "pack", [dict(packed, content=text)])
            except Harness as exc:
                arm("reject packed " + label, exc.code == IDENTITY_ERROR)
            else:
                arm("reject packed " + label, False)
        cited = dict(entityKind="evidence_span", entityId="ev_a", evidenceId="ev_a",
                     entityRevision=revision, provenanceUri=citation["uri"])
        provenance = [dict(kind="provenance_uri", uri=citation["uri"]), dict(kind="search_document", docId="ev_a")]
        searched = dict(docId="ev_a", content=packed["content"], provenance=provenance, metadata=dict(
            session_id="test", start_line="1", end_line="1", content_hash=digest,
            kind="evidence_span", producer_kind="cass_import", provenance_uri=citation["uri"],
            span_kind="message", role="user", screening_version="1", instruction_risk="none",
            secret_redaction_status="clean", search_eligibility="admitted", pack_eligibility="admitted",
            content=packed["content"], content_truncated=False,
            security_policy_epoch="7", canonical_provenance_revision="3"))
        for label, changed in (
            ("wrong visible text", dict(searched, content="other")),
            ("absent visible text", {k: v for k, v in searched.items() if k != "content"}),
            ("spurious truncation", dict(searched, content_truncated=True)),
            ("missing sources", dict(searched, provenance=[])),
            ("foreign document", dict(searched, provenance=[provenance[0], dict(provenance[1], docId="ev_b")])),
            ("additional source", dict(searched, provenance=provenance + [provenance[0]])),
        ):
            try:
                check_recovered_evidence({"ev_a": original}, "search", [changed])
            except Harness as exc:
                arm("reject search " + label, exc.code == IDENTITY_ERROR)
            else:
                arm("reject search " + label, False)
        for key, value in (("content", "other"), ("content_truncated", 0), ("role", "assistant"),
                           ("producer_kind", "other"), ("span_kind", "summary"), ("screening_version", "2"),
                           ("secret_redaction_status", "redacted"), ("instruction_risk", "high"),
                           ("search_eligibility", "denied"), ("pack_eligibility", "denied"),
                           ("provenance_uri", "cass-session://other#L1-1")):
            changed = dict(searched, metadata=dict(searched["metadata"], **{key: value}))
            try:
                check_recovered_evidence({"ev_a": original}, "search", [changed])
            except Harness as exc:
                arm("reject changed search " + key, exc.code == IDENTITY_ERROR)
            else:
                arm("reject changed search " + key, False)
        for length in (240, 241):
            body = "é" * (length - len("user: "))
            record = json.dumps(dict(type="user", message=dict(role="user", content=body)))
            digest_at_limit = excerpt_hash(record)
            span = dict(original, excerpt=record, contentHash=digest_at_limit, canonicalExcerptHash=digest_at_limit)
            preview = "user: " + "é" * 234 + ("..." if length == 241 else "")
            hit = dict(searched, content=preview[:240] + ("…" if length == 241 else ""),
                       metadata=dict(searched["metadata"], content=preview,
                       content_hash=digest_at_limit, content_truncated=length == 241))
            if length == 241:
                hit["content_truncated"] = True
            arm(f"search preview at {length} Unicode characters",
                check_recovered_evidence({"ev_a": span}, "search", [hit]) == 1)
        spaced = "user: a\n" + " " * 232 + "long tail"
        record = json.dumps(dict(type="user", message=dict(role="user", content=spaced.removeprefix("user: "))))
        folded_digest = excerpt_hash(record)
        span = dict(original, excerpt=record, contentHash=folded_digest, canonicalExcerptHash=folded_digest)
        folded = dict(searched, content="user: a ...", metadata=dict(
            searched["metadata"], content=spaced[:240] + "...", content_truncated=True, content_hash=folded_digest))
        arm("visible preview can fit after collapsing a truncated metadata preview",
            check_recovered_evidence({"ev_a": span}, "search", [folded]) == 1)
        for surface, malformed in (("pack", dict(packed, startLine="1")),
                                   ("pack", dict(packed, endLine=True)),
                                   ("pack", dict(packed, sourceIndex=True)),
                                   ("pack", dict(packed, sourceIndex=2)),
                                   ("search", dict(searched, metadata=dict(searched["metadata"], start_line=1)))):
            try:
                check_recovered_evidence({"ev_a": original}, surface, [malformed])
            except Harness:
                arm(f"{surface} rejects invalid source coordinates", True)
            else:
                arm(f"{surface} rejects invalid source coordinates", False)
        for surface, hit in [
            ("pack", packed),
            ("citation", cited),
            ("search", searched),
        ]:
            arm(f"{surface} checks admitted source", check_recovered_evidence(
                {"ev_a": original}, surface, [hit]) == 1)
            for label, bad in [("revoked", denied), ("quarantined", quarantined),
                               ("other subject", dict(original, sessionId="other")),
                               ("stale epoch", dict(original, securityPolicyEpoch=0)),
                               ("other epoch", dict(original, securityPolicyEpoch=8)),
                               ("other revision", dict(original, canonicalProvenanceRevision=4)),
                               ("boolean epoch", dict(original, securityPolicyEpoch=True)),
                               ("overflow", dict(original, canonicalProvenanceRevision=2**32))]:
                try:
                    check_recovered_evidence({"ev_a": bad}, surface, [hit])
                except Harness:
                    arm(f"{surface} rejects {label} evidence", True)
                else:
                    arm(f"{surface} rejects {label} evidence", False)
            wrong = "blake3:" + "a" * 64
            altered = (dict(hit, metadata=dict(hit["metadata"], entity_revision=wrong))
                       if surface == "search" else dict(hit, entityRevision=wrong))
            try:
                check_recovered_evidence({"ev_a": original}, surface, [altered])
            except Harness:
                arm(f"{surface} rejects a well-formed foreign revision", True)
            else:
                arm(f"{surface} rejects a well-formed foreign revision", False)
        for label, citations in [("empty", []), ("malformed", ["citation"]),
                                 ("duplicate", [citation, citation]),
                                 ("wrong lines", [dict(citation, locator="L2-3")]),
                                 ("wrong session", [dict(citation, uri="cass-session://other#L1-1")])]:
            try:
                check_recovered_evidence({"ev_a": original}, "pack", [dict(packed, provenance=citations)])
            except Harness:
                arm(f"reject {label} recovery citation", True)
            else:
                arm(f"reject {label} recovery citation", False)
        def selection(rows):
            sources = [source for row in rows for source in row["provenance"]]
            return {"items": [dict(row, rank=i, tokenCost=1, estimatedTokens=1, feasible=True, sourceIndex=1)
                              for i, row in enumerate(rows, 1)],
                    "provenanceFooter": dict(memoryCount=len({r["memoryId"] for r in rows if "memoryId" in r}),
                                             evidenceCount=sum("evidenceSpanId" in r for r in rows),
                                             ruleCount=sum("ruleId" in r for r in rows),
                                             sourceCount=len(sources), schemes=sorted({s["scheme"] for s in sources})),
                    "budget": dict(maxTokens=1600, usedTokens=len(rows)),
                    "selectionAudit": dict(selectedCount=len(rows), candidateCount=len(rows), omittedCount=0,
                                           budgetLimit=1600, budgetUsed=len(rows)),
                    "skippedTotal": 0, "skipped": []}

        fields = dict(section="evidence", why="query match", scores={"relevance": 1, "utility": 1})
        pack = selection([dict(packed, **fields, content="use version 1")])
        item = pack["items"][0]
        selected = recovery_selection(pack)
        audit = pack["selectionAudit"]
        skips = [dict(memoryId=f"mem_{i:026d}", reason="token_budget_exceeded", rejectedAt="selection",
                      feasible=False, tokens=1) for i in range(50)]
        capped = dict(pack, skippedTotal=51, skipped=skips,
                      selectionAudit=dict(audit, candidateCount=52, omittedCount=51))
        arm("recovery binds capped omissions", recovery_selection(capped)["omissions"] != selected["omissions"])
        native = dict(pack, selectionAudit=dict(audit, candidateCount=2, omittedCount=1))
        arm("native omissions need no skipped memory", recovery_selection(native)["candidates"] == 2)
        empty_pack = selection([])
        empty_pack["selectionAudit"].update(candidateCount=49, omittedCount=49)
        empty_pack.update(skippedTotal=3, skipped=capped["skipped"][:3])
        arm("all candidates can be omitted", recovery_selection(empty_pack)["ranked"] == [])
        memory = dict(fields, memoryId=skips[0]["memoryId"], content="note",
                      provenance=[dict(uri="ee-mem://note", scheme="ee-mem")])
        one = dict(selection([memory]), skippedTotal=1, selectionAudit=native["selectionAudit"])
        redundant = dict(skips[0], reason="redundant_candidate")
        arm("redundant variant of a selected memory", checked_pack_items(dict(one, skipped=[redundant])) == one["items"])
        suppressed = dict(skips[1], reason="contradiction_suppressed", feasible=True)
        arm("suppressed candidate can be feasible", checked_pack_items(dict(one, skipped=[suppressed])) == one["items"])
        for field, value in (("memoryId", "m"), ("tokens", False), ("tokens", -1), ("reason", "unknown"),
                             ("rejectedAt", []), ("feasible", True), ("couldFitWithBudget", 2**32)):
            try:
                checked_pack_items(dict(one, skipped=[dict(skips[1], **{field: value})]))
            except Harness:
                arm("reject malformed skipped " + field + "=" + str(value), True)
            else:
                arm("reject malformed skipped " + field + "=" + str(value), False)
        footer = pack["provenanceFooter"]
        for label, altered in (
            ("absent total", {k: v for k, v in pack.items() if k != "skippedTotal"}),
            ("boolean total", dict(pack, skippedTotal=False)),
            ("missing list", dict(pack, skipped=None)),
            ("truncated list", dict(capped, skipped=capped["skipped"][:-1])),
            ("malformed list", dict(native, skippedTotal=1, skipped=[None])),
            ("more skipped memories than omissions", dict(pack, skippedTotal=1, skipped=skips[:1])),
            ("empty skip", dict(one, skipped=[{}])),
            ("selected and over budget", dict(one, skipped=skips[:1])),
            ("repeated budget omission", dict(capped, skipped=[skips[1], *skips[1:]])),
            ("missing footer", {k: v for k, v in pack.items() if k != "provenanceFooter"}),
            ("missing count", dict(pack, provenanceFooter={k: v for k, v in footer.items() if k != "sourceCount"})),
            ("false count", dict(pack, provenanceFooter=dict(footer, memoryCount=False))),
            ("wrong evidence count", dict(pack, provenanceFooter=dict(footer, evidenceCount=0))),
            ("wrong rule count", dict(pack, provenanceFooter=dict(footer, ruleCount=1))),
            ("wrong schemes", dict(pack, provenanceFooter=dict(footer, schemes=[]))),
            ("absent omissions", dict(pack, selectionAudit={k: v for k, v in audit.items() if k != "omittedCount"})),
            ("negative omissions", dict(pack, selectionAudit=dict(audit, candidateCount=0, omittedCount=-1))),
            ("boolean omissions", dict(pack, selectionAudit=dict(audit, omittedCount=False))),
            ("oversized score", dict(pack, items=[dict(item, scores=dict(item["scores"], marginalGain=10**400))])),
            ("malformed budget", dict(pack, budget=[1])),
            ("inflated sum", dict(pack, items=[dict(item, tokenCost=2, estimatedTokens=2)])),
        ):
            try:
                recovery_selection(altered)
            except Harness:
                arm("reject recovery " + label, True)
            else:
                arm("reject recovery " + label, False)
        arm("additional unversioned evidence never counts as a version change",
            not recovery_selection(selection([item, dict(item, evidenceSpanId="ev_b")]))["versions"])
        for version, expected in [("0.9.0", True), ("0.8.4", False)]:
            before_version = recovery_selection(dict(pack, items=[dict(item, content="use 0.8.4")]))
            after_version = recovery_selection(dict(pack, items=[dict(item, content="use " + version)]))
            arm(f"version change classified {expected}",
                (before_version["versions"] != after_version["versions"]) == expected)
        lost = dict(item, content="use 0.8.4")
        retained = dict(item, evidenceSpanId="ev_b", content="use 0.9.0")
        items = [lost, retained, memory, retained]
        try:
            measured_rows("pack", 0, pack_response(selection(items)), "")
        except Harness as exc:
            arm("duplicate identity cannot inflate pack precision",
                str(exc) == "duplicate identity in pack selection")
        else:
            arm("duplicate identity cannot inflate pack precision", False)
        inventory = {"ev_a": denied, "ev_b": original}
        counts = dict(admitted=1, denied=1, quarantined=0)
        reported = dict(sourceSearch=counts, sourcePack=counts)
        check_recovery_admission(inventory, reported, "source")
        for name, rows, counts_report in (
            ("missing admission", inventory, None),
            ("invalid eligibility", {"ev_a": dict(original, searchEligibility=[])}, reported),
        ):
            try:
                check_recovery_admission(rows, counts_report, "source")
            except Harness:
                arm("reject " + name, True)
            else:
                arm("reject " + name, False)
        for name, value in (("boolean", True), ("float", 1.0), ("negative", -1)):
            try:
                check_recovery_admission(inventory, dict(reported, sourcePack=dict(counts, denied=value)), "source")
            except Harness:
                arm(f"reject {name} source admission count", True)
            else:
                arm(f"reject {name} source admission count", False)
        source = recovery_selection(selection(items))
        other = recovery_selection(selection([retained, dict(memory, content="use 0.9.1")]))
        omissions, admitted = recovery_omissions(items, source, other, inventory)
        ranks = recovery_omission_ranks(admitted, (["ev_a", "ev_b"], {}), (["ev_b"], {}), set())
        arm("lost duplicates join search by identity without retaining evidence",
            ranks == [dict(pack_rank=4, positive_relevance=True, supports_lost_concept=False,
                           source_search_rank=2, restored_search_rank=1)])
        ranks = recovery_omission_ranks([(1, "ev_c", False)], ([], {}), ([], {}), {"ev_c"})
        arm("zero relevance and absence from both searches stay distinct",
            ranks == [dict(pack_rank=1, positive_relevance=False, supports_lost_concept=True,
                           source_search_rank=None, restored_search_rank=None)])
        picked = recovery_selected_ranks(checked_pack_items(selection(items)))
        arm("duplicate selections preserve the first rank of each typed identity",
            picked == {("evidence_span", "ev_a"): 1, ("evidence_span", "ev_b"): 2, ("memory", memory["memoryId"]): 3})
        why = dict(schema="ee.why_not_selected.v2", entity={"kind": "evidence_span", "id": "ev_c"},
                   taskHash="a" * 64, selected=False, tokenBudgetFrontier=dict(maxTokens=1600, usedTokens=130),
                   primaryReason="represented_by_other_item", retrievalStageReached="selection",
                   reasonSource="authoritative", representedBy={"kind": "evidence_span", "id": "ev_b"},
                   representativeSelected=True, message="private explanation detail")

        def explain(data):
            return recovery_explanation(data, "ev_c", "a" * 64, 1600, 130, picked)

        arm("recovery reports the selected representative rank without identity or text",
            explain(why) == dict(reason="represented_by_other_item", stage="selection",
                                 source="authoritative", representative_rank=2))
        unselected = dict(why, representedBy={"kind": "evidence_span", "id": "ev_d"},
                          representativeSelected=False)
        arm("a representative can itself lose selection", explain(unselected)["representative_rank"] is None)
        miss = {k: v for k, v in why.items() if k not in ("representedBy", "representativeSelected")}
        miss.update(primaryReason="not_retrieved", retrievalStageReached="retrieval", reasonSource="reconstructed")
        arm("a reconstructed retrieval miss stays distinct from a proven filter",
            explain(miss) == dict(reason="not_retrieved", stage="retrieval", source="reconstructed"))
        trimmed = dict(miss, primaryReason="omitted_by_candidate_pool", reasonSource="authoritative",
                       candidatePoolCutoff=dict(rank=97, limit=96))
        arm("the first rank outside the pack pool is an observed retrieval decision",
            explain(trimmed) == dict(reason="omitted_by_candidate_pool", stage="retrieval", source="authoritative",
                                     candidate_rank=97, candidate_limit=96))
        for label, changed in (
            ("missing cutoff", dict(trimmed, candidatePoolCutoff=None)),
            ("different effective pool", dict(trimmed, candidatePoolCutoff=dict(rank=97, limit=48))),
            ("unearned selection scores", dict(trimmed, scores=dict(targetRelevance=0.5))),
            ("inside pool", dict(trimmed, candidatePoolCutoff=dict(rank=96, limit=96))),
            ("boolean limit", dict(trimmed, candidatePoolCutoff=dict(rank=97, limit=True))),
            ("unexpected cutoff", dict(miss, candidatePoolCutoff=trimmed["candidatePoolCutoff"])),
            ("inferred cutoff", dict(trimmed, reasonSource="reconstructed")),
            ("foreign target", dict(why, entity=why["representedBy"])),
            ("wrong query", dict(why, taskHash="b" * 64)),
            ("different budget", dict(why, tokenBudgetFrontier=dict(maxTokens=4000, usedTokens=130))),
            ("different selection", dict(why, tokenBudgetFrontier=dict(maxTokens=1600, usedTokens=121))),
            ("selected target", dict(why, selected=True)),
            ("missing representative", dict(why, representedBy=None)),
            ("self representation", dict(why, representedBy=why["entity"])),
            ("wrong rank witness", dict(why, representativeSelected=False)),
            ("untyped selection flag", dict(why, representativeSelected=1)),
            ("unknown decision", dict(why, primaryReason="private text")),
            ("unearned authority", dict(miss, reasonSource="authoritative")),
            ("unrelated representative", dict(miss, representativeSelected=False)),
        ):
            try:
                explain(changed)
            except Harness:
                arm(f"reject {label} in restored why-not", True)
            else:
                arm(f"reject {label} in restored why-not", False)
        arm("withheld and still eligible versions stay distinct, including duplicate selections",
            omissions == {"missing_by_eligibility": {
                "withheld": {"items": 1, "versioned": 1},
                "still_admitted": {"items": 1, "versioned": 1},
                "non_evidence": {"items": 1, "versioned": 0}},
                "distinct_versions_lost": 1, "distinct_versions_gained": 1})
        moved = recovery_selection(selection(list(reversed(items))))
        delta = recovery_pack_delta(source, moved)
        arm("repeat report distinguishes reordering from membership or version loss",
            delta["first_rank_delta"] == 1 and delta["missing"] == delta["added"] == 0
            and not delta["version_multiset_changed"] and "ranked" in delta["different"])
        truncated = recovery_pack_delta(source, dict(source, ranked=source["ranked"][:-1]))
        arm("repeat report catches a lost duplicate after a common prefix",
            truncated["first_rank_delta"] == len(items) and truncated["missing"] == 1)
        score_only = recovery_pack_delta(selected, dict(selected, scores=[]))
        arm("repeat report isolates score changes without exposing evidence",
            score_only["different"] == ["scores"] and score_only["first_rank_delta"] is None
            and item["content"] not in json.dumps(score_only))
        same, admitted = recovery_omissions(items, source, moved, {"ev_a": original, "ev_b": original})
        arm("rank-only differences lose no evidence or versions",
            not admitted and not any(row["items"] for row in same["missing_by_eligibility"].values())
            and not (same["distinct_versions_lost"] or same["distinct_versions_gained"]))
        try:
            recovery_omissions(items, source, other, {"ev_b": original})
        except Harness:
            arm("a missing inventory row cannot explain a withdrawn selection", True)
        else:
            arm("a missing inventory row cannot explain a withdrawn selection", False)
        # Two equivalent decisions and a separate confirmation. Losing the
        # confirmation while retaining two decisions still loses one fact.
        judged = {"decision", "confirmation"}
        args = (judged, {"test": "s"}, {"s": 4},
                {"s": [(1, "decision"), (2, "decision"), (3, "confirmation"), (4, "other")]})
        decision, copy, confirmation, noise = [
            dict(item, evidenceSpanId=key, sessionId="test", startLine=i, endLine=i,
                 content=version, provenance=[])
            for i, (key, version) in enumerate(
                [("a", "0.8.4"), ("b", "0.8.4"), ("c", "0.9.0"), ("d", "0.9.1")], 1)]
        baseline = recovery_support([decision, copy, confirmation, noise], *args)
        reduced = recovery_support([copy, decision], *args)
        policy = dict.fromkeys(("a", "b", "c", "d"), original)
        diff = recovery_support_diff(baseline, reduced, policy)
        arm("only the omitted confirmation supports a lost concept",
            recovery_lost_support(baseline, reduced) == {"c"})
        arm("duplicate decisions cannot hide a missing eligible confirmation",
            diff == {"source": 2, "restored": 1, "gained": 0, "lost": 1,
                     "lost_with_admitted_source_hit": 1, "lost_only_withheld_source_hits": 0,
                     "concept_version_pairs_lost": 1, "concept_version_pairs_gained": 0})
        revoked = recovery_support_diff(baseline, reduced, dict(policy, c=denied))
        arm("loss of explicitly withdrawn support stays visible",
            revoked["lost_only_withheld_source_hits"] == 1 and not revoked["lost_with_admitted_source_hit"])
        mixed = recovery_support_diff(baseline, recovery_support([confirmation], *args), dict(policy, a=denied))
        arm("one admitted equivalent prevents attributing the loss to withdrawal",
            mixed["lost_with_admitted_source_hit"] == 1 and not mixed["lost_only_withheld_source_hits"])
        equivalent = recovery_support([copy, confirmation], *args)
        arm("an equivalent record prevents assigning concept loss to a changed rank",
            not recovery_lost_support(baseline, equivalent))
        arm("exact equivalents preserve coverage without counting unrelated versions",
            not any(v for k, v in recovery_support_diff(baseline, equivalent, policy).items()
                    if k not in {"source", "restored"}))
        swapped = recovery_support([dict(copy, content="0.9.0"), dict(confirmation, content="0.8.4")], *args)
        changed = recovery_support_diff(baseline, swapped, policy)
        arm("versions exchanged between two facts cannot cancel",
            changed["lost"] == changed["gained"] == 0
            and changed["concept_version_pairs_lost"] == changed["concept_version_pairs_gained"] == 2)
        hit = dict(docId="a", lexicalScore=0.5, fastScore=0.4, relevanceScore=0.3, score=0.2)
        sibling = dict(hit, docId="b", lexicalScore=0.2)
        search = checked_search(dict(results=[hit, sibling], resultCount=2))
        reversed_search = checked_search(dict(results=[sibling, hit], resultCount=2))
        order = recovery_search_diff(search, reversed_search)
        arm("search rank swap preserves per-ID scores",
            order["first_rank_delta"] == 1 and not any(order["changed_scores"].values()))
        single_lane = {k: v for k, v in hit.items() if k != "lexicalScore"}
        one = checked_search(dict(results=[single_lane], resultCount=1))
        for label, score in [("null", None), ("zero", 0)]:
            other = checked_search(dict(results=[dict(hit, lexicalScore=score)], resultCount=1))
            arm(f"omitted lexical score differs from {label}",
                recovery_search_diff(one, other)["changed_scores"]["lexicalScore"] == 1)
        altered_hit = checked_search(dict(results=[dict(hit, lexicalScore=0.7)], resultCount=1))
        delta = recovery_search_diff(search, altered_hit)
        arm("search isolates changed component and missing tail",
            delta["first_rank_delta"] == 2 and delta["missing"] == 1 and
            delta["changed_scores"]["lexicalScore"] == sum(delta["changed_scores"].values()) == 1)
        for label, hits in [("duplicate", [hit, hit]), ("invalid", [dict(hit, score=float("nan"))]),
                            ("oversized", [dict(hit, lexicalScore=10**400)]),
                            ("incomplete", [{"docId": "a", "score": 1}])]:
            try:
                measured_rows("search", 0, {"schema": "ee.response.v2", "success": True, "data": dict(
                    command="search", status="success", errors=[], results=hits, resultCount=len(hits))}, "")
            except Harness:
                arm(f"recovery search rejects {label} results", True)
            else:
                arm(f"recovery search rejects {label} results", False)
        multiple = selection([dict(memory, provenance=[*memory["provenance"], citation])])
        first_source = recovery_selection(multiple)
        multiple["items"][0]["sourceIndex"] = 2
        arm("recovery distinguishes citation indices", first_source["citations"] != recovery_selection(multiple)["citations"])
        for field, value, component in (("entityRevision", "blake3:" + "b" * 64, "ranked"),
                                        ("content", "use version 2", "ranked"),
                                        ("section", "other", "ranked"),
                                        ("provenance", [dict(citation, uri="cass-session://other#L1-1")], "citations")):
            altered = recovery_selection(dict(pack, items=[dict(item, **{field: value})]))
            arm(f"selection distinguishes {field}", altered[component] != selected[component])
        for field, value in (("provenance", []), ("provenance", [{}]), ("entityRevision", "r2"),
                             ("memoryId", "mem_extra"), ("rank", 2), ("rank", True),
                             ("sourceIndex", True), ("sourceIndex", 0), ("sourceIndex", 2),
                             ("provenance", [dict(citation, scheme="")]),
                             ("why", ""), ("scores", None), ("scores", {"utility": 1}),
                             ("scores", dict(relevance=-0.01, utility=1)), ("scores", dict(relevance=0, utility=1.01)),
                             ("selectedCount", True), ("candidateCount", 0), ("candidateCount", 2), ("tokenCost", 2),
                             ("feasible", False), ("budgetLimit", 800), ("budgetUsed", 2)):
            altered = selection([item])
            target = altered["selectionAudit"] if field in altered["selectionAudit"] else altered["items"][0]
            target[field] = value
            try:
                recovery_selection(altered)
            except Harness:
                arm(f"reject incomplete selection {field}={value}", True)
            else:
                arm(f"reject incomplete selection {field}={value}", False)
        print("RANK and EMBEDDING arms:")
        relevant = {"a", "b"}
        arm("ideal order gives unit scores", rank_quality_at_10([{"a"}, {"b"}], relevant) == (1, 1))
        rr, gain = rank_quality_at_10([set(), {"a"}, {"a"}, {"b"}], relevant)
        expected_gain = (1 / math.log2(3) + 1 / math.log2(5)) / (1 + 1 / math.log2(3))
        arm("misses and duplicate hits consume ranks", rr == 0.5 and math.isclose(gain, expected_gain))
        arm("multi-label hits earn at most one gain per rank",
            rank_quality_at_10([relevant, relevant], relevant) == rank_quality_at_10([{"a"}], relevant))
        arm("rank ten is included", rank_quality_at_10([set()] * 9 + [relevant], relevant)[0] == 0.1)
        arm("rank eleven is excluded", rank_quality_at_10([set()] * 10 + [relevant], relevant) == (0, 0))
        arm("empty hit lists contribute zero", rank_quality_at_10([], relevant) == (0, 0))
        observed = {"fast_model_id": "baseline", "mode": "neural_local", "semantic": True,
                    "vector_coverage": {"total": 2, "embedded": 2}}
        status = {"success": True, "data": {"embedding": observed}}
        arm("accept the actual neural model", checked_embedding(status, "baseline")["semantic"])
        for name, bad in (
            ("missing status", None),
            ("error status", dict(status, success=False)),
            ("contradictory model status", dict(status, error={})),
            ("fallback warning", dict(status, degraded=[{"code": "embed_model_unavailable"}])),
            ("wrong model", dict(status, data={"embedding": dict(observed, fast_model_id="other")})),
            ("hash fallback", dict(status, data={"embedding": dict(observed, mode="deterministic_hash")})),
            ("nonsemantic", dict(status, data={"embedding": dict(observed, semantic=False)})),
            ("no vectors", dict(status, data={"embedding": dict(observed, vector_coverage=None)})),
            ("empty index", dict(status, data={"embedding": dict(
                observed, vector_coverage={"total": 0, "embedded": 0})})),
            ("malformed counts", dict(status, data={"embedding": dict(
                observed, vector_coverage={"total": 1, "embedded": True})})),
            ("partial coverage", dict(status, data={"embedding": dict(
                observed, vector_coverage={"total": 2, "embedded": 1})})),
        ):
            try:
                checked_embedding(bad, "baseline")
            except Harness as error:
                arm(f"reject {name}", error.code in {"embedding_identity_mismatch", "missing_embedding_identity"})
            else:
                arm(f"reject {name}", False)
        print("PLATFORM arms -- the macOS /var symlink refusal must be impossible:")
        alias_base = os.path.join(scratch, "alias-base")
        physical = os.path.join(scratch, "physical")
        os.makedirs(physical)
        os.symlink(physical, alias_base)
        # tempfile caches its directory at first use, so setting TMPDIR here does
        # nothing once allocate_physical_root has already run -- the first draft of
        # this arm passed through the real TMPDIR and proved nothing.
        previous_tmpdir = tempfile.tempdir
        tempfile.tempdir = alias_base
        try:
            allocated = allocate_physical_root(prefix="selftest-")
        finally:
            tempfile.tempdir = previous_tmpdir
        arm(f"a root allocated under a symlinked TMPDIR resolves physical: {allocated}",
            allocated.startswith(os.path.realpath(physical)))
        arm("the allocated root does not retain the symlink alias",
            not allocated.startswith(alias_base + os.sep))
        try:
            assert_no_symlink_component(os.path.join(alias_base, "bin", "cass"), "planted path")
            arm("TWIN: the symlink assertion fires on a planted symlink component", False)
        except Harness as error:
            arm("TWIN: the symlink assertion fires, naming the offending component",
                "alias-base" in str(error))
        try:
            install_cass_fixture(alias_base)
            arm("TWIN: install_cass_fixture refuses a root with a symlink component", False)
        except Harness:
            arm("TWIN: install_cass_fixture refuses a root with a symlink component", True)

        print(f"ENV arms -- the passthrough must use the REGISTERED name ({MODEL_DIR_ENV}):")
        registered = registered_env_names()
        arm(f"src/config/env_registry.rs parsed: {len(registered)} EE_* names "
            f"(an empty read would make the next two arms vacuous)", len(registered) > 20)
        arm(f"{MODEL_DIR_ENV} is registered", MODEL_DIR_ENV in registered)
        arm(f"{DOWNLOAD_ENV} is registered", DOWNLOAD_ENV in registered)
        arm("TWIN: the dead name EE_MODEL_DIR is NOT registered, so it configured nothing",
            "EE_MODEL_DIR" not in registered)
        arm(f"model_env('/m') exports exactly {MODEL_DIR_ENV}",
            model_env("/m") == {MODEL_DIR_ENV: "/m"})
        arm(f"model_env(None, 'off') exports exactly {DOWNLOAD_ENV}",
            model_env(None, "off") == {DOWNLOAD_ENV: "off"})
        arm("model_env(None) exports nothing, so the DEFAULT policy is what gets measured",
            model_env(None) == {})

        print("DIAGNOSTIC arms -- ee writes error envelopes to STDOUT, not stderr:")
        for malformed in ('{"success":false,"success":true}', '{"data":{"count":1,"count":0}}',
                          '[NaN]', '[Infinity]', '[-Infinity]', '[1e999]'):
            for command in (None, "search"):
                label = f"reject ambiguous or nonfinite JSON for {command or 'replay'} {malformed}"
                try:
                    parse_observation(malformed, command=command)
                except Harness as error:
                    arm(label, error.code == ("ee_invalid_json" if command else None))
                else:
                    arm(label, False)
        stub = _write_stub(scratch, "ee-error-stub", ERROR_ENVELOPE_STUB)
        code, payload, _, err = run_ee(stub, ["index", "status"], dict(os.environ), scratch)
        described = describe_envelope(payload, err)
        arm(f"the stub failed as expected (exit {code}, empty stderr {not err.strip()})",
            code == 5 and not err.strip())
        arm(f"the harness message carries the code: {described[:70]}",
            "index_incompatible" in described)
        arm("the harness message carries the message", "does not match" in described)
        arm("the harness message carries the repair", "ee index rebuild" in described)
        silent = _write_stub(scratch, "ee-silent-stub", SILENT_STUB)
        code, payload, _, err = run_ee(silent, ["index", "status"], dict(os.environ), scratch)
        silent_described = describe_envelope(payload, err)
        arm(f"TWIN: a binary that prints nothing reports why, not the empty string "
            f"({silent_described!r})", silent_described == "no JSON on stdout")

        print("FAIL-CLOSED arms -- a measured zero on a non-empty corpus is a harness error:")
        healthy = {"scenario_hit_at_5": {"value": 0.925}, "recall_at_5": {"mean": 0.0375},
                   "FAR": {"packed_items": 29}, "UTR": {"value": 1.0}}
        arm("healthy metrics pass the guard",
            zero_guard(healthy, [], 4009, 40) is None)
        arm("TWIN THAT MUST NOT FIRE: label-exact recall_at_5 0.0 at scale is NOT refused, "
            "because the oracle's seeded copies deflate it by design",
            zero_guard(dict(healthy, recall_at_5={"mean": 0.0}), [], 12009, 20) is None)
        problem = zero_guard(dict(healthy, scenario_hit_at_5={"value": 0.0}),
                             [{"pack_degraded": ["index_incompatible"]}], 4009, 40)
        arm(f"TWIN: scenario_hit_at_5 0.0 on 4009 records is refused: {str(problem)[:60]}",
            problem is not None and "must not be empty" in problem)
        arm("the refusal names the degraded code that caused it",
            problem is not None and "index_incompatible" in problem)
        arm("TWIN: zero packed items is refused",
            zero_guard(dict(healthy, FAR={"packed_items": 0}), [], 4009, 40) is not None)
        arm("TWIN: a null UTR is refused",
            zero_guard(dict(healthy, UTR={"value": None}), [], 4009, 40) is not None)
        empty = zero_guard(healthy, [], 0, 40)
        arm(f"an EMPTY corpus is refused distinctly, not as a product zero: {str(empty)[:50]}",
            empty is not None and "empty world" in empty)
        arm("zero judged queries is refused too", zero_guard(healthy, [], 4009, 0) is not None)

        print("ABSENT-SURFACE arms -- an absent surface says so; it is not a null:")
        present = {"data": {"evidenceAdmission": {"admitted": 988, "quarantined": 3021}}}
        arm("TWIN THAT MUST NOT FIRE: a present surface returns its own value",
            surface_or_unavailable(present, "evidence_admission", "evidenceAdmission",
                                   surface="evidence admission")
            == {"admitted": 988, "quarantined": 3021})
        absent = surface_or_unavailable({"data": {"spansImported": 7}},
                                        "evidence_admission", "evidenceAdmission",
                                        surface="evidence admission")
        arm(f"an absent surface reports status=unavailable, not null "
            f"({absent.get('status')!r})", absent.get("status") == "unavailable")
        arm("the unavailable record carries a reason naming the surface and the spellings "
            "it looked for",
            "evidence admission" in absent.get("reason", "")
            and "evidenceAdmission" in absent.get("reason", ""))
        # The inverse defect: the `or` chain this replaced dropped a genuine zero,
        # which would publish an absent surface for a real measurement of none.
        arm("TWIN: a genuine zero survives and is NOT reported as unavailable",
            surface_or_unavailable({"data": {"spansImported": 0}}, "spans_imported",
                                   "spansImported", surface="imported-span count") == 0)

        print("PROVISIONING arms -- a missing cass emulator must name itself:")
        try:
            install_cass_fixture(os.path.join(scratch, "provision-present"))
            arm("TWIN THAT MUST NOT FIRE: a present emulator source installs cleanly", True)
        except Harness as error:
            arm(f"TWIN THAT MUST NOT FIRE: a present emulator source installs cleanly "
                f"(got {error})", False)
        # Simulated by rebinding HERE, not by deleting the fixture: HERE is read
        # only by install_cass_fixture after import, so the swap is exactly this
        # scoped, and no arm of this self-test may remove a file from the repo.
        previous_here = globals()["HERE"]
        globals()["HERE"] = os.path.join(scratch, "no-fixture-here")
        os.makedirs(globals()["HERE"], exist_ok=True)
        try:
            install_cass_fixture(os.path.join(scratch, "provision-missing"))
            arm(f"a missing cass emulator raises {CASS_UNAVAILABLE}", False)
        except Harness as error:
            arm(f"a missing cass emulator raises {CASS_UNAVAILABLE} (got {error.code!r})",
                error.code == CASS_UNAVAILABLE)
            arm("the refusal names the absent source instead of reporting a metric zero",
                "cass_fixture.py" in str(error))
        finally:
            globals()["HERE"] = previous_here

        print("SHAPE-PRECHECK arms -- an envelope-stripped corpus must be refused:")
        shape_root = os.path.join(scratch, "shape")
        shape_corpus = os.path.join(shape_root, "corpus")
        shape_workspace = os.path.join(shape_root, "ws")
        os.makedirs(shape_workspace)
        shape_manifest = generate.generate(shape_corpus, shape_workspace, 43, 0)
        arm(f"TWIN THAT MUST NOT FIRE: the generated corpus passes its own precheck "
            f"({len(shape_manifest['sessions'])} sessions, "
            f"{shape_manifest['total_records']} records)",
            generate.validate(shape_corpus) == [])
        victim = os.path.join(shape_corpus, shape_manifest["sessions"][0]["path"])
        with open(victim, encoding="utf-8") as handle:
            lines = handle.read().splitlines()
        stripped = json.loads(lines[0])
        # Envelope fields, not body content: the precheck's job is to refuse a
        # corpus whose records no longer carry the shape ee's importer reads.
        removed = sorted(k for k in ("sessionId", "uuid", "timestamp") if k in stripped)
        for key in removed:
            del stripped[key]
        lines[0] = json.dumps(stripped)
        with open(victim, "w", encoding="utf-8") as handle:
            handle.write("\n".join(lines) + "\n")
        problems = generate.validate(shape_corpus)
        arm(f"an envelope-stripped record is refused by the shape precheck "
            f"({len(problems)} problem(s) after removing {removed})", bool(problems))
        arm("the refusal names the missing envelope fields, not a metric value",
            any("missing envelope fields" in problem for problem in problems))

        print("GOLDEN-CONTRACT arms -- tests/golden/probe-fail-closed.snap is consumed and enforced:")
        golden_raw = read_to_string("tests/golden/probe-fail-closed.snap")
        golden_contract = json.loads(golden_raw)
        live_contract = fail_closed_contract_snapshot()
        arm("tests/golden/probe-fail-closed.snap parses as ee.real_corpus_probe.fail_closed_contract.v1",
            golden_contract.get("schema") == "ee.real_corpus_probe.fail_closed_contract.v1")
        arm("live fail-closed contract matches tests/golden/probe-fail-closed.snap",
            live_contract == golden_contract)
        mutated_contract = dict(live_contract, provisioning_refusal_code="mutated_code")
        arm("TWIN: a mutated fail-closed contract does NOT match tests/golden/probe-fail-closed.snap",
            mutated_contract != golden_contract)

        print("ENFORCE-GATE arms -- .50 per-metric enforce checks and plausible-irrelevant control:")
        plain = dict(content="意味のある説明", estimatedTokens=19, tokenCost=19, feasible=True)
        noisy = dict(content='{"msg_id":"scaffolding"}', estimatedTokens=1, tokenCost=1, feasible=True)
        budget = dict(pack=dict(budget=dict(maxTokens=40, usedTokens=20),
                                selectionAudit=dict(budgetUsed=20, budgetLimit=40)))
        arm("token costs, not character lengths, set the useful-content lower bound",
            pack_token_counts(budget, [plain, noisy], 40) == (19, 20))
        source, other_source, withheld = (f"ev_{i:026d}" for i in range(3))
        proposal = dict(candidateId="curate_" + "0" * 26, proposedContent="Try the local clock", persisted=True,
                        sourceIds=[source], sourceType="agent_inference", topicKey="clock",
                        contentHash=excerpt_hash("Try the local clock"))
        review = dict(command="review session", schema="ee.review.session.v2", workspaceId="corpus",
                      workspacePath="ws", databasePath="ws/.ee/ee.db", sessionId="s",
                      sessionProvenanceUri="cass-session://s", proposeMode=True, dryRun=False,
                      durableMutation=True, candidateCount=1, candidates=[proposal], topicCount=1, evidenceSpanCount=1)
        index = dict(command="index_status", databasePath="ws/.ee/ee.db", indexDir="ws/.ee/index",
                     elapsedMs=100.5, health="stale")

        def receipt(command, data, schema="ee.response.v2"):
            payload = dict(schema=schema, success=True, data=data)
            check_measurement_receipt(command, payload, 0.101, "ws", "corpus", set())
            if command[0] == "review":
                return proposal_texts(data, command[2], {source})

        propose = ["review", "session", "s", "--propose"]
        status_command = ["index", "status"]
        receipt(status_command, index)
        arm("a complete proposal inventory contributes its full text",
            receipt(propose, review) == ["Try the local clock"])
        arm("no proposals cause no write",
            receipt(propose, dict(review, candidateCount=0, candidates=[], topicCount=0, durableMutation=False)) == [])
        existing = dict(proposal, candidateId="curate_" + "1" * 26, persisted=False)
        arm("repeated proposals need no new write",
            receipt(propose, dict(review, candidates=[existing], durableMutation=False)) == ["Try the local clock"])
        arm("one new proposal makes a mixed review a write",
            len(receipt(propose, dict(review, candidateCount=2, candidates=[existing, proposal]))) == 2)

        def score_proposals(first=proposal, second_id=existing["candidateId"]):
            sessions = [dict(path=s, slug=s, core=True) for s in ("s", "t")]
            judgments = dict(learn=[dict(arc=s, accept_any=[["local clock"]]) for s in ("s", "t")],
                             must_not_propose=[])
            span = dict(sessionId="s", producerKind="cass_import", searchEligibility="admitted")
            evidence = {source: span, other_source: dict(span, sessionId="t"),
                        withheld: dict(span, searchEligibility="quarantined")}

            def measure_review(name, command):
                sid = command[2]
                row = first if sid == "s" else dict(proposal, candidateId=second_id, sourceIds=[other_source])
                data = dict(review, sessionId=sid, sessionProvenanceUri=f"cass-session://{sid}", candidates=[row])
                return 0, dict(data=data), 0.1

            return learn_metrics(measure_review, dict(sessions=sessions), {"s": "s", "t": "t"},
                                 judgments, evidence)["PAP"]

        arm("distinct proposals can earn credit for the same lesson in different sessions",
            score_proposals()["accepted_arcs"] == 2)
        for label, changes in (
            ("missing proposal evidence", dict(sourceIds=[])),
            ("other session evidence", dict(sourceIds=[other_source])),
            ("quarantined proposal evidence", dict(sourceIds=[withheld])),
            ("unrelated source type", dict(sourceType="manual")),
            ("mismatched proposal content", dict(proposedContent="A different local clock")),
            ("malformed proposal identity", dict(candidateId="other")),
        ):
            try:
                score_proposals(dict(proposal, **changes))
            except Harness:
                arm("reject " + label, True)
            else:
                arm("reject " + label, False)
        for command, valid_receipt, changes in (
            (propose, review, dict(command="capture", schema="other", databasePath="other",
                                   workspacePath="other", workspaceId="other", dryRun=True, proposeMode=False,
                                   sessionProvenanceUri="cass-session://other", durableMutation=1,
                                   evidenceSpanCount=True, topicCount=False,
                                   candidates=[dict(proposal, persisted=1)])),
            (status_command, index, dict(command="status", databasePath="other", indexDir="other", elapsedMs=102)),
        ):
            for field, value in {"envelope": "other", **changes}.items():
                label = f"reject inconsistent {command[0]} {field}"
                try:
                    if field == "envelope":
                        receipt(command, valid_receipt, value)
                    else:
                        receipt(command, dict(valid_receipt, **{field: value}))
                except Harness:
                    arm(label, True)
                else:
                    arm(label, False)
        scales = [(n, [0.1, 0.2, 9.0]) for n in (1000, 5006, 50003)]
        arm("constant medians yield zero write slope despite outliers", write_cost_slope(scales) == 0)
        arm("linear write cost yields unit slope",
            math.isclose(write_cost_slope([(n, [n / 1000] * 3) for n, _ in scales]), 1.0))
        memory, job = "mem_" + "0" * 26, "sidx_" + "1" * 26
        written = dict(command="remember", workspace_id="corpus", database_path="ws/.ee/ee.db",
                       persisted=True, dry_run=False, indexStatus="indexed", index_status="indexed",
                       content=write_workload(0), memoryId=memory, memory_id=memory,
                       indexJobId=job, index_job_id=job)
        arm("completed indexed write", checked_write(written, 0) == written["memoryId"])
        seen_writes = set()

        def write_receipt(schema="ee.response.v2", **changes):
            check_write_receipt(dict(schema=schema, data=dict(written, **changes)), "ws", "corpus", seen_writes)

        for label, changes in (
            ("wrong write schema", dict(schema="other")),
            ("wrong write command", dict(command="search")),
            ("different write workspace", dict(workspace_id="other")),
            ("different write database", dict(database_path="other/.ee/ee.db")),
            ("inconsistent memory aliases", dict(memory_id="mem_" + "1" * 26)),
            ("inconsistent job aliases", dict(index_job_id="sidx_" + "0" * 26)),
            ("inconsistent index status", dict(index_status="pending")),
            ("missing job", dict(indexJobId=None, index_job_id=None)),
        ):
            try:
                write_receipt(**changes)
            except Harness:
                arm("reject " + label, not seen_writes)
            else:
                arm("reject " + label, False)
        write_receipt()
        arm("bind write to both identities", seen_writes == {memory, job})
        seen_packs = set()

        first_id, repeat_id = "pack_" + "1" * 26, "pack_" + "2" * 26

        def pack_receipt(ledger=repeat_id, seconds=0.5, elapsed=500, command="pack", schema="ee.response.v2",
                         task="task", packed="task", maximum=40, pack_schema="ee.pack.v2"):
            pack = dict(schema=pack_schema, query=packed, hash="same-selection", slo=dict(actuals=dict(elapsedMs=elapsed)))
            data = dict(command=command, ledgerPackId=ledger, pack=pack, request=dict(query=task, maxTokens=maximum))
            check_measurement_receipt(["pack", "task", "--max-tokens", "40"], dict(schema=schema, data=data),
                                      seconds, "ws", "corpus", seen_packs)

        pack_receipt(first_id)
        for label, changes in (
            ("reused first pack", dict(ledger=first_id)),
            ("missing ledger ID", dict(ledger=None)),
            ("wrong ledger type", dict(ledger=memory)),
            ("overflowing ledger ID", dict(ledger="pack_" + "8" * 26)),
            ("wrong response schema", dict(schema="other")),
            ("wrong pack schema", dict(pack_schema="other")),
            ("wrong pack command", dict(command="context")),
            ("different task requested", dict(task="other")),
            ("different task packed", dict(packed="other")),
            ("different requested token budget", dict(maximum=41)),
            ("impossible internal time", dict(seconds=0.499)),
            ("negative internal time", dict(elapsed=-1)),
            ("boolean internal time", dict(elapsed=False)),
            ("missing internal time", dict(elapsed=None)),
        ):
            try:
                pack_receipt(**changes)
            except Harness:
                arm("reject " + label, seen_packs == {first_id})
            else:
                arm("reject " + label, False)
        pack_receipt(repeat_id, elapsed=0)
        arm("distinct invocations can select identical packs", seen_packs == {first_id, repeat_id})

        def search_receipt(options, *, mode="hybrid", limit=10, stats=None, **changes):
            scope = dict(strictSourceMode=False, memoryScope="swarm", strictScope=False)
            metrics = dict(**scope, sourceModeRequested=mode, sourceModeApplied=mode, fallbackApplied=False,
                           requestedLimit=limit, returnedCount=2, errorCount=0, elapsedMs=100.5)
            metrics.update(stats or {})
            data = dict({"request": dict(**scope, sourceMode=mode), "elapsedMs": 100.5000004,
                         "resultCount": 2, "metrics": metrics, "query": "task"}, **changes)
            check_measurement_receipt(["search", "task", *options], dict(data=data), 0.101,
                                      "ws", "corpus", seen_packs)

        lexical = ["--source-mode", "lexical_only", "--limit", "5"]
        for label, options, changes in (
            ("rounded hybrid timing", ["--limit", "10"], {}),
            ("lexical fallback", [], dict(stats=dict(sourceModeApplied="lexical_only", fallbackApplied=True))),
            ("lexical retention", lexical, dict(mode="lexical_only", limit=5)),
        ):
            try:
                search_receipt(options, **changes)
            except Harness:
                arm("allow " + label, False)
            else:
                arm("allow " + label, True)
        for label, options, changes in (
            ("substituted lexical mode", [], dict(mode="lexical_only")),
            ("hybrid retention read", lexical, dict(limit=5)),
            ("retention switched lanes", lexical, dict(mode="lexical_only", limit=5,
                stats=dict(sourceModeApplied="hybrid", fallbackApplied=True))),
            ("retention ignored limit", lexical, dict(mode="lexical_only")),
            ("missing search request", [], dict(request=None)),
            ("missing search metrics", [], dict(metrics=None)),
            ("substituted search scope", [], dict(stats=dict(memoryScope="workspace"))),
            ("inconsistent strict scope", [], dict(stats=dict(strictScope=True))),
            ("integer strict source mode", [], dict(stats=dict(strictSourceMode=0))),
            ("contradictory requested lane", [], dict(stats=dict(sourceModeRequested="lexical_only"))),
            ("missing fallback flag", [], dict(stats=dict(sourceModeApplied="semantic_only"))),
            ("spurious fallback", [], dict(stats=dict(fallbackApplied=True))),
            ("wrong default search limit", [], dict(limit=20)),
            ("boolean search limit", [], dict(limit=True)),
            ("overfull search page", ["--limit", "1"], dict(limit=1)),
            ("reported fewer search hits", [], dict(stats=dict(returnedCount=1))),
            ("boolean zero hits", [], dict(resultCount=0, stats=dict(returnedCount=False))),
            ("search metric error", [], dict(stats=dict(errorCount=1))),
            ("other search task", [], dict(query="other")),
            ("boolean search time", [], dict(elapsedMs=True)),
            ("negative search time", [], dict(elapsedMs=-1)),
            ("contradictory metric time", [], dict(stats=dict(elapsedMs=80))),
            ("invalid metric time", [], dict(stats=dict(elapsedMs=math.nan))),
            ("search longer than process", [], dict(elapsedMs=101.01, stats=dict(elapsedMs=101.01))),
        ):
            try:
                search_receipt(options, **changes)
            except Harness:
                arm("reject " + label, True)
            else:
                arm("reject " + label, False)
        for label, invalid in (
            ("missing token costs", lambda: pack_token_counts(budget, [plain, {}], 40)),
            ("boolean token costs", lambda: pack_token_counts(budget, [plain, dict(noisy, estimatedTokens=True)], 40)),
            ("conflicting token costs", lambda: pack_token_counts(budget, [plain, dict(noisy, tokenCost=2)], 40)),
            ("boolean token alias", lambda: pack_token_counts(budget, [plain, dict(noisy, tokenCost=True)], 40)),
            ("infeasible selection", lambda: pack_token_counts(budget, [plain, dict(noisy, feasible=False)], 40)),
            ("different selection limit", lambda: pack_token_counts(
                dict(pack=dict(budget["pack"], selectionAudit=dict(budgetUsed=20, budgetLimit=41))),
                [plain, noisy], 40)),
            ("inflated token budget", lambda: pack_token_counts(budget, [plain], 40)),
            ("foreign review", lambda: proposal_texts(review, "other", {source})),
            ("repeated proposal across sessions", lambda: score_proposals(second_id=proposal["candidateId"])),
            ("wrong admitted span count", lambda: proposal_texts(review, "s", {source, other_source})),
            ("duplicate proposal sources", lambda: proposal_texts(dict(
                review, evidenceSpanCount=2, candidates=[dict(proposal, sourceIds=[source, source])]),
                "s", {source, other_source})),
            ("unreported review write", lambda: receipt(propose, dict(review, durableMutation=False))),
            ("spurious review write", lambda: receipt(propose, dict(review, candidates=[existing]))),
            ("truncated proposal population", lambda: receipt(propose, dict(review, candidateCount=2))),
            ("duplicated proposals", lambda: proposal_texts(dict(
                review, candidateCount=2, candidates=review["candidates"] * 2), "s", {source})),
            ("missing scale", lambda: write_cost_slope(scales[:2])),
            ("duplicate scale", lambda: write_cost_slope([scales[0], scales[0], scales[2]])),
            ("nonfinite sample", lambda: write_cost_slope([*scales[:2], (50001, [1, 1, math.inf])])),
            ("zero sample", lambda: write_cost_slope([*scales[:2], (50001, [1, 0, 1])])),
            ("missing write", lambda: checked_write(dict(persisted=False), 0)),
            ("deferred write cost", lambda: checked_write(dict(written, indexStatus="pending"), 0)),
            ("wrong write identity", lambda: checked_write(dict(written, memoryId="other"), 0)),
            ("same job for different writes", lambda: write_receipt(memory_id="mem_" + "1" * 26,
                                                                    memoryId="mem_" + "1" * 26)),
            ("same memory with another job", lambda: write_receipt(index_job_id="sidx_" + "2" * 26,
                                                                    indexJobId="sidx_" + "2" * 26)),
        ):
            try:
                invalid()
            except Harness:
                arm("reject " + label, True)
            else:
                arm("reject " + label, False)
        why = f"  Source: ee-mem://{memory}. Why: "
        lexical = why + "Relevance 1.0000 via lexical match (8.06)."
        lesson = f"Workspace: /work\n- {HOOK_LESSON}\n"
        recall = f"1. {memory} · src/lib.rs · semantic/fact · current\n   {HOOK_LESSON}"

        def delivery(command, text, **overrides):
            ambient = dict(text=text, budgetTokens=1072, usedTokens=120, omittedBlocks=0)
            ambient.update(overrides)
            payload = dict(schema="ee.response.v2", fields="command,ambientContext",
                           data=dict(command=command, ambientContext=ambient))
            return hook_delivery(payload, command, "/work", memory)["delivered"]

        arm("lexical explanation credits the exact returned lesson", delivery("orient", lesson + lexical))
        arm("recency cannot earn lexical credit", not delivery("orient", lesson + why + "Selected by recency."))
        arm("an echoed task cannot earn lexical credit", not delivery("orient", "Workspace: /work\n" + HOOK_TASK))
        arm("a different memory cannot earn lexical credit",
            not delivery("orient", lesson + lexical.replace(memory, "mem_" + "1" * 26)))
        arm("the exact grounded edit earns credit", delivery("recall", recall))
        arm("empty edit is a miss", not delivery("recall", ""))
        arm("wrong anchor is a miss", not delivery("recall", recall.replace("lib.rs", "other.rs")))
        arm("missing lesson body is a miss", not delivery("recall", recall.splitlines()[0]))
        for label, body, overrides in (
            ("foreign hook workspace", lesson.replace("/work", "/elsewhere"), {}),
            ("boolean utilization", lesson, dict(usedTokens=True)),
            ("inflated budget", lesson, dict(budgetTokens=1072.0)),
            ("overspent budget", lesson, dict(usedTokens=1073)),
        ):
            try:
                delivery("orient", body + lexical, **overrides)
            except Harness:
                arm("reject " + label, True)
            else:
                arm("reject " + label, False)
        def profile_control(*, fingerprint=None, index_checks=1, spans=None, budget=40,
                            target="pack", seconds=0.01, mode="hybrid"):
            task = "release café"

            def measure(name, argv):
                command = argv[0]
                pack = command == "pack"
                expected = ["pack", task, "--max-tokens", "40"] if pack else ["search", task, "--limit", "10"]
                if name != "profile." + command or argv != [*expected, "--explain-performance"]:
                    raise AssertionError("unexpected performance workload")
                query = dict(textIncluded=False, lengthBytes=len(task.encode()),
                             fingerprint=fingerprint if fingerprint is not None else excerpt_hash(task))
                reads = (dict(dbOpenCount=2, packRecordWrites=1, memoryBatchReads=2, tagBatchReads=3, focusStateReads=1)
                         if pack else dict(memoryReads=0, tagReads=0))
                reads.update(indexStatusChecks=index_checks, artifactLinkReads=0)
                timings = [dict(name="total" if pack else "search::requestTotal", elapsedMs=10)]
                if pack:
                    timings.append(dict(name="embedderPrepare", elapsedMs=3.5))
                plan = dict(maxTokens=budget) if pack else dict(requestedLimit=10)
                plan.update(sourceModeRequested=mode if command == target else "hybrid",
                            sourceModeApplied="lexical-only", fallbackApplied=True)
                if command == target and spans is not None:
                    timings = spans
                data = dict(command=command, query=query, queryPlan=plan, timings=timings, dbReads=reads)
                wall = seconds if command == target else 0.01
                return 0, dict(schema="ee.explain.performance.v1", success=True, data=data), wall

            return read_profiles(measure, task, 40)

        profiles = profile_control()
        warning = dict(code="embed_model_receipt_stale", repair="untrusted repair text")
        status_data = dict(command="status", workspace=dict(root="/work"))
        status_report = dict(schema="ee.response.v2", success=True, data=status_data, degraded=[warning])
        advice = model_receipt_advisory(0, status_report, "/work")
        arm("point to the existing receipt refresh without copying diagnostic text",
            advice and advice["code"] == warning["code"] and "ee model fetch embedding-default" in advice["repair"]
            and warning["repair"] not in json.dumps(advice))
        for label, rc, report in (
            ("failed status", 1, status_report),
            ("contradictory status", 0, dict(status_report, error=None)),
            ("unreadable status", 0, None),
            ("other workspace", 0, dict(status_report, data=dict(status_data, workspace=dict(root="/elsewhere")))),
            ("other command", 0, dict(status_report, data=dict(status_data, command="pack"))),
            ("nested code", 0, dict(status_report, degraded=[dict(detail=warning)])),
            ("unrelated warning", 0, dict(status_report, degraded=[dict(code="graph_skyline_disabled")])),
        ):
            arm("no model advice on " + label, model_receipt_advisory(rc, report, "/work") is None)
        arm("profile separates clocks and preserves unobserved spans",
            profiles["pack"]["wall_seconds"] == 0.01 and profiles["pack"]["embedder_prepare_ms"] == 3.5
            and profiles["pack"]["reported_db_reads"]["tagBatchReads"] == 3
            and profiles["search"]["embedder_prepare_ms"] is None)
        for label, changes in (
            ("wrong query", dict(fingerprint=excerpt_hash("other"))),
            ("different budget", dict(budget=41)),
            ("boolean index check", dict(index_checks=True)),
            ("missing spans", dict(spans=[])),
            ("wrong pack source request", dict(mode="lexical-only")),
            ("wrong search source request", dict(target="search", mode="lexical-only")),
            ("missing pack total", dict(spans=[dict(name="search::requestTotal", elapsedMs=5)])),
            ("missing search total", dict(target="search", spans=[dict(name="total", elapsedMs=5)])),
            ("boolean wall time", dict(seconds=True)),
            ("nonfinite wall time", dict(seconds=math.nan)),
            ("short pack wall time", dict(seconds=0.009)),
            ("short search wall time", dict(target="search", seconds=0.009)),
            ("impossible preparation", dict(spans=[dict(name="total", elapsedMs=8),
                                                   dict(name="embedderPrepare", elapsedMs=11)])),
            ("impossible admission", dict(target="search", spans=[
                dict(name="search::requestTotal", elapsedMs=8), dict(name="search::candidateAdmission", elapsedMs=11)])),
            ("impossible visibility", dict(spans=[dict(name="total", elapsedMs=8),
                                                  dict(name="search::evidenceLiveAdmissionVisibility", elapsedMs=11)])),
            ("duplicate spans", dict(spans=[dict(name="total", elapsedMs=2)] * 2)),
            ("nonfinite elapsed", dict(spans=[dict(name="total", elapsedMs=math.inf)])),
        ):
            try:
                profile_control(**changes)
            except Harness:
                arm("reject profile " + label, True)
            else:
                arm("reject profile " + label, False)
        sample_metrics = {
            "UTR": token_ratio(19, 20),
            "TTFUC": {"pack_p50_seconds": 1.637, "pack_max_seconds": 2.469,
                      "process": "fresh_cli_per_call", "cache": "first_then_repeat_no_eviction", "units": "seconds",
                      "cold_seconds": 2.0, "warm_seconds": 0.4, "useful": True},
            "hooks": {"spans": 5000, **{k: dict(cold_seconds=1, warm_seconds=0.3,
                                                  cold=dict(delivered=True), warm=dict(delivered=True))
                                       for k in timing_commands()}},
            "recall_at_5": {"mean": 0.7583, "queries": 40, "distractors_in_top5": 0},
            "equivalent_recall_at_5": {"mean": 0.7583, "queries": 40, "distractors_in_top5": 0},
            "FAR": {"value": 0.0431, "packed_items": 1670, "distractor_items": 72, "relevant_items": 102, "target": "<= 0.05"},
            "scenario_hit_at_5": {"value": 0.975},
            "pack_scenario_precision": {"value": 0.0784},
            "pack_exact_precision": {"value": 0.0611},
            "pack_query_coverage": {"value": 0.5, "relevant_queries": 20, "queries": 40},
            "PAP": {"precision": 1.0, "recall": 0.8333, "proposals": 5, "polluted": 0},
            "WCS": {"remember_p50_seconds": 1.503, "corpus_records": 123},
        }
        enforced_ok = evaluate_enforced_metrics(sample_metrics, 5000, 40, enforce_latency=True)
        arm("TWIN THAT MUST NOT FIRE: healthy release metrics pass all enforced checks",
            enforced_ok["failed_count"] == 0 and enforced_ok["enforced_count"] >= 7)
        for metric, key, value, check in (
            ("TTFUC", "pack_p50_seconds", 2.00001, "latency"),
            ("TTFUC", "pack_p50_seconds", 0, "latency"),
            ("TTFUC", "cold_seconds", 2.00001, "latency"),
            ("TTFUC", "warm_seconds", 0.40001, "latency"),
            ("TTFUC", "units", "milliseconds", "latency"),
            ("TTFUC", "process", "daemon", "latency"),
            ("TTFUC", "cache", None, "latency"),
            ("TTFUC", "useful", False, "latency"),
            ("hooks", "spans", 4999, "hook_budget"),
            ("hooks", "pre_edit_recall", dict(sample_metrics["hooks"]["pre_edit_recall"], warm_seconds=0.301),
             "hook_budget"),
            ("hooks", "session_start_orient", dict(sample_metrics["hooks"]["session_start_orient"],
                                                  cold=dict(delivered=False)), "hook_budget"),
            ("UTR", "value", True, "pack_usefulness_utr"),
            ("equivalent_recall_at_5", "distractors_in_top5", False, "top5_no_distractors"),
            ("PAP", "polluted", False, "learn_quality"),
            ("scenario_hit_at_5", "value", 1.1, "scenario_hit_at_5"),
            ("WCS", "slope", -math.inf, "wcs_slope"),
        ):
            altered = dict(sample_metrics)
            altered[metric] = dict(altered[metric], **{key: value})
            rejected = evaluate_enforced_metrics(altered, 5000, 40, enforce_latency=True)["failures"]
            arm(f"reject {metric}.{key}={value}", [f["check"] for f in rejected] == ["real_corpus_" + check])
        for count, failed in ((1999, "admission_far"), (2000, None), (2001, "pack_relevance_survival")):
            altered = dict(sample_metrics, pack_exact_precision={"value": 0.05},
                           FAR={"value": 0.05, "packed_items": count, "relevant_items": 100,
                                "distractor_items": 100})
            rejected = evaluate_enforced_metrics(altered, 123, 40)["failures"]
            arm(f"grade 100/{count} before rounding",
                [f["check"] for f in rejected] == (["real_corpus_" + failed] if failed else []))
        empty = {"schema": "ee.response.v2", "success": True, "data": {
            "command": "search", "status": "no_results", "results": [], "errors": [], "resultCount": 0}}
        arm("an explicit empty search is valid", measured_rows("search", 0, empty, "") == [])
        quote = dict(index=1, span=dict(byteStart=2, byteEnd=7), text="café")
        other = dict(index=1, span=dict(byteStart=0, byteEnd=3), text="tea")
        answer = dict(answerText="[1] café", citations=[quote])
        conflict = [answer, dict(answerText="[1] tea", citations=[other])]

        def ask_record(**fields):
            return {"schema": "ee.response.v2", "success": True,
                    "data": {"schema": "ee.ask.v1", "question": "which", "abstained": False,
                             "answerText": None, "citations": [], "sides": None, **fields}}

        arm("ordinary Ask binds UTF-8 citation bytes to the delivered answer",
            checked_ask_citations(ask_record(**answer), "which") == [quote])
        arm("both conflict sides contribute citations in display order",
            checked_ask_citations(ask_record(sides=conflict), "which") == [quote, other])
        arm("abstention hints cannot become citations",
            checked_ask_citations(ask_record(abstained=True, nearestEvidence=[quote]), "which") == [])
        sid = "sess_00000000000000000000000001"
        filename = "ask-reader.jsonl"
        records = [
            dict(type="user", message=dict(role="user", content="é café")),
            dict(type="response_item", payload=dict(type="message", role="assistant",
                                                    content=[dict(type="output_text", text="tea")])),
            dict(type="summary", summary="two drinks"),
            dict(type="response_item", payload=dict(type="reasoning", summary="private")),
        ]
        path = pathlib.Path(scratch) / filename
        generate.write_jsonl(path, records)
        record_lines = path.read_text(encoding="utf-8").splitlines()
        digests = [excerpt_hash(line) for line in record_lines]

        def replay_quote(line, offset, text, changes=None):
            key = f"ev_{line:026d}"
            content = digests[line - 1]
            source = dict(original, sessionId=sid, startLine=line, endLine=line,
                          excerpt=record_lines[line - 1], contentHash=content, canonicalExcerptHash=content)
            source.update(changes or {})
            row = dict(cited, index=1, evidenceId=key, entityId=key, text=text,
                       entityRevision=evidence_revision(key, source["contentHash"], 3, 7),
                       provenanceUri=f"cass-session://{sid}#L{line}-{line}",
                       span=dict(byteStart=offset, byteEnd=offset + len(text.encode())))
            reply = ask_record(answerText="[1] " + text, citations=[row])
            return observed_ask(reply, "which", {key: source}, {sid: filename},
                                {filename: len(records)}, scratch)[1]

        for line, offset, text in [(1, 9, "café"), (2, 0, "assistant: tea"), (3, 9, "two drinks")]:
            arm(f"Ask reader bytes from authored record {line}",
                replay_quote(line, offset, text) == [(filename, line, line)])
        for label, args in [("same-length substitution", (1, 9, "latte")),
                            ("shifted range", (1, 8, "café")),
                            ("search denied", (1, 9, "café", dict(searchEligibility="denied"))),
                            ("pack denied", (1, 9, "café", dict(packEligibility="denied"))),
                            ("changed stored excerpt", (1, 9, "café", dict(excerpt=record_lines[1]))),
                            ("changed authored digest", (1, 9, "café", dict(
                                excerpt=record_lines[1], contentHash=digests[1], canonicalExcerptHash=digests[1]))),
                            ("reasoning record", (4, 0, "private"))]:
            try:
                replay_quote(*args)
            except Harness:
                arm("reject Ask " + label, True)
            else:
                arm("reject Ask " + label, False)
        for label, record in (
            ("wrong question", ask_record(**answer, question="other")),
            ("uncited answer", ask_record()),
            ("invalid Unicode", ask_record(answerText="[1] \ud800", citations=[dict(quote, text="\ud800")])),
            ("answer changed", ask_record(answerText="[1] tea", citations=[quote])),
            ("character offsets", ask_record(answerText="[1] café", citations=[
                dict(quote, span=dict(byteStart=2, byteEnd=6))])),
            ("one conflict side", ask_record(sides=conflict[:1])),
            ("two answer shapes", ask_record(**answer, sides=conflict)),
            ("abstention with answer", ask_record(**answer, abstained=True)),
            ("extraction failed", dict(ask_record(abstained=True),
                                       degraded=[dict(code="ask_extractiveness_violated")]))):
            try:
                checked_ask_citations(record, "which")
            except Harness:
                arm("reject Ask " + label, True)
            else:
                arm("reject Ask " + label, False)
        for label, command, code, payload in (
            ("failed search", "search", 1, empty),
            ("wrong search envelope", "search", 0, dict(empty, schema="other")),
            ("wrong search command", "search", 0, dict(empty, data=dict(empty["data"], command="ask"))),
            ("absent search errors", "search", 0, dict(empty, data={
                k: v for k, v in empty["data"].items() if k != "errors"})),
            ("boolean count", "search", 0, dict(empty, data=dict(empty["data"], resultCount=False))),
            ("no retrieval lane", "search", 0, dict(empty, degraded=[dict(code="search_unavailable")])),
            ("missing search results", "search", 0, {"success": True, "data": {}}),
            ("failed envelope", "search", 0, dict(empty, success=False)),
            ("contradictory empty search", "search", 0, dict(empty, error=None)),
            ("contradictory abstention", "ask", 0, dict(success=True, data=dict(abstained=True), error={})),
            ("missing pack items", "pack", 0, {"success": True, "data": {"pack": {}}}),
            ("non-boolean abstention", "ask", 0, {"success": True, "data": {"abstained": "false"}}),
            ("failed ask", "ask", 1, {"success": True, "data": {"abstained": True}}),
        ):
            try:
                operation = measured_data if command == "ask" else measured_rows
                operation(command, code, payload, "")
            except Harness:
                arm("reject " + label, True)
            else:
                arm("reject " + label, False)
        for suffix, allowed in [("", True), (".001", True), (".999", True), (".1000", True),
                                (".4294967295", True), (".4294967296", False), (".00", False),
                                (".000", False), (".0001", False), (".backup", False)]:
            arm(f"retention directory index.previous{suffix}", retained_index_name("index.previous" + suffix) is allowed)

        def retention_control(*, baseline=0, duplicate=False, indexed=True, altered=None,
                              missing=(), swap_bytes=False, wrong_read=None, republished=False,
                              renamed=False, read_mode="lexical_only", altered_hit=None):
            def states():
                yield {"index": dict(generation=baseline, logical_bytes=20)}
                for number in range(1, 201):
                    state = {"index": dict(generation=number, logical_bytes=20 + number),
                             "index.previous": dict(generation=number - 1, logical_bytes=19 + number)}
                    if number >= 2:
                        state["index.previous.001"] = dict(generation=number - 2, logical_bytes=18 + number)
                    if number == 200 and altered:
                        state["index.previous"].update(altered)
                    if number == 200:
                        for name in missing:
                            state.pop(name)
                        if swap_bytes:
                            state["index.previous"]["logical_bytes"] += 1
                            state["index.previous.001"]["logical_bytes"] -= 1
                    yield state
                if republished:
                    state["index"]["generation"] += 1
                if renamed:
                    state["index.previous.002"] = state.pop("index.previous")
                yield state

            def measure(name, command):
                if command[0] == "search":
                    number = int(name.rsplit(".", 1)[1])
                    memory = f"mem_{number:026d}"
                    hit = dict(docId=memory, memoryId=memory, source="lexical", content=command[1],
                               provenance=[dict(kind="search_document", docId=memory)],
                               metadata=dict(content=command[1], content_truncated=False,
                                             level="semantic", kind="fact"),
                               score=1.0, relevanceScore=1.0)
                    if wrong_read == number:
                        hit["memoryId"] = "mem_" + "0" * 26
                    if altered_hit:
                        hit.update(altered_hit)
                    data = dict(command="search", query=command[1], status="success", errors=[],
                                request=dict(sourceMode=read_mode), resultCount=1, results=[hit])
                    return 0, dict(schema="ee.response.v2", success=True, data=data), 0.1
                number = 1 if duplicate else int(name.split(".")[1])
                status = "indexed" if indexed else "pending"
                return 0, dict(data=dict(memoryId=f"mem_{number:026d}", memory_id=f"mem_{number:026d}",
                                         content=command[1], indexStatus=status, index_status=status,
                                         level="semantic", kind="fact", persisted=True, dry_run=False)), 0.1

            return measure_retention(measure, states().__next__)

        publications = retention_control()
        arm("200 distinct indexed memories advance the baseline",
            len(publications) == 200 and publications[0]["retained_generations"] == [0]
            and publications[-1]["retained_generations"] == [199, 198]
            and publications[-1]["index_logical_bytes"] == 220
            and publications[-1]["retained_logical_bytes"] == 437)
        for label, fields in (("stale first publication", {"baseline": 1}),
                              ("repeated memory", {"duplicate": True}),
                              ("duplicate rollback point", {"altered": dict(generation=198)}),
                              ("stale rollback point", {"altered": dict(generation=197)}),
                              ("missing older rollback point", {"missing": ("index.previous.001",)}),
                              ("lost rollback history", {"missing": ("index.previous", "index.previous.001")}),
                              ("same total with changed generation sizes", {"swap_bytes": True}),
                              ("lost first write", {"wrong_read": 1}),
                              ("lost middle write", {"wrong_read": 100}),
                              ("lost newest write", {"wrong_read": 200}),
                              ("readback republished the index", {"republished": True}),
                              ("readback moved a rollback directory", {"renamed": True}),
                              ("wrong readback mode", {"read_mode": "hybrid"}),
                              ("readback without provenance", {"altered_hit": dict(provenance=[])}),
                              ("unrelated readback source", {"altered_hit": dict(
                                  provenance=[dict(kind="search_document", docId="other")])}),
                              ("unrelated readback metadata", {"altered_hit": dict(
                                  metadata=dict(content="other", content_truncated=False,
                                                level="semantic", kind="fact"))}),
                              ("future rollback point", {"altered": dict(generation=201)}),
                              ("boolean logical size", {"altered": dict(logical_bytes=True)}),
                              ("pending index", {"indexed": False})):
            try:
                retention_control(**fields)
            except Harness:
                arm("reject " + label, True)
            else:
                arm("reject " + label, False)
        for description, rows, expected in (
            ("200 advancing writes", publications, True),
            ("incomplete retention series", publications[:-1], False),
            ("stalled generation", publications[:-1] + [dict(publications[-1], generation=199)], False),
            ("third retained generation", publications[:-1] + [dict(publications[-1], retained=3)], False),
            ("wrong ordinal", publications[:-1] + [dict(publications[-1], write=199)], False),
            ("boolean count", publications[:-1] + [dict(publications[-1], retained=True)], False),
            ("empty retained bytes", publications[:-1] + [dict(publications[-1], retained_logical_bytes=0)], False),
            ("wrong retained identity", publications[:-1] + [dict(publications[-1], retained_generations=[199, 197])], False),
            ("wrong retained total", publications[:-1] + [dict(publications[-1], retained_logical_bytes=438)], False),
            ("lost fallback", publications[:-1] + [dict(publications[-1], retained=1,
                retained_generations=[199], retained_logical_bytes=219)], False),
            ("missing latency", publications[:-1] + [dict(publications[-1], seconds=None)], False),
        ):
            result = evaluate_enforced_metrics(dict(sample_metrics, retention=rows), 123, 40)
            retention = [row for row in result["checks"] if row["check"] == "real_corpus_retention"]
            arm(description, len(retention) == 1 and retention[0]["passed"] is expected
                and result["failed_count"] == int(not expected))
        bad_utr = evaluate_enforced_metrics(
            dict(sample_metrics, UTR={"value": 0.65}), 123, 40
        )
        arm("TWIN: v0.16.0-class UTR (0.65 < 0.95) is rejected by enforce gate",
            any(f["check"] == "real_corpus_pack_usefulness_utr" for f in bad_utr["failures"]))
        bad_pap = evaluate_enforced_metrics(
            dict(sample_metrics, PAP={"precision": 0.0, "recall": 0.0, "polluted": 2}), 123, 40
        )
        arm("TWIN: v0.16.0-class PAP (0/10 proposals) is rejected by enforce gate",
            any(f["check"] == "real_corpus_learn_quality" for f in bad_pap["failures"]))
        bad_lat = evaluate_enforced_metrics(
            dict(sample_metrics, TTFUC=dict(sample_metrics["TTFUC"], cold_seconds=8.7)),
            5000, 40, enforce_latency=True
        )
        arm("TWIN: v0.16.0-class cold latency (8.7s > 2.0s) is rejected when latency enforced",
            any(f["check"] == "real_corpus_latency" and f["observed"]["cold_seconds"] == 8.7
                for f in bad_lat["failures"]))
        plausible_irrelevant = apply_plausible_irrelevant_control(sample_metrics)
        pi_eval = evaluate_enforced_metrics(plausible_irrelevant, 123, 40)
        arm("PLAUSIBLE-IRRELEVANT CONTROL: UTR and named-distractor FAR still pass their individual checks",
            plausible_irrelevant["UTR"]["value"] >= 0.95
            and plausible_irrelevant["FAR"]["value"] <= 0.05)
        arm("PLAUSIBLE-IRRELEVANT CONTROL: enforce gate rejects the run on relevance survival",
            any(f["check"] == "real_corpus_pack_relevance_survival" for f in pi_eval["failures"]))

        print("EXACT-RECORD arms -- variants, provenance, and query-level grading:")
        exact_record_self_test(scratch, arm, sample_metrics)

        if ee:
            print(f"END-TO-END controls against {ee}:")
            # The control runs with downloads off so it is hermetic and offline:
            # a gate must not pull a 489 MB model, and the lexical embedder is a
            # coherent configuration that retrieves. A baseline run measuring the
            # neural path supplies EE_PROBE_MODEL_DIR instead.
            hermetic = dict(os.environ, EE_PROBE_EMBED_DOWNLOAD="off")
            hermetic.pop("EE_PROBE_MODEL_DIR", None)
            if keep:
                # Retain the two child reports with the self-test evidence.
                hermetic["TMPDIR"] = scratch

            def run_control(mode):
                options = ["--keep"] if keep else []
                result = subprocess.run(
                    [sys.executable, "-I", __file__, "--ee", ee, "--target-records", "0", mode, *options],
                    capture_output=True, text=True, timeout=7200, env=hermetic)
                return result.returncode, parse_observation(result.stdout or "{}")

            positive_exit, summary = run_control("--enforce")
            metrics = summary.get("metrics", {})
            recall = (metrics.get("recall_at_5") or {}).get("mean")
            utr = (metrics.get("UTR") or {}).get("value")
            enforced = summary.get("enforced_checks", {})
            arm(f"POSITIVE CONTROL (--enforce): the probe exits 0 (got {positive_exit}; "
                f"harness_error={summary.get('harness_error')}; "
                f"failed_count={enforced.get('failed_count')})",
                positive_exit == 0
                and summary.get("mode") == "enforce"
                and enforced.get("failed_count") == 0)
            arm(f"POSITIVE CONTROL: recall_at_5 mean > 0 (got {recall})",
                isinstance(recall, (int, float)) and recall > 0)
            arm(f"POSITIVE CONTROL: UTR is not null (got {utr})", utr is not None)
            arm("POSITIVE CONTROL: candidate_identity is recorded",
                isinstance((summary.get("candidate_identity") or {}).get("version"), str))
            arm("POSITIVE CONTROL: the emulator grades the full inspected inventory",
                summary.get("grading", {}).get("supply", {}).get("spans") == 123
                and set(metrics.get("eligible_concepts", {})) == {"search", "pack", "citation"})
            live_pi = evaluate_enforced_metrics(
                apply_plausible_irrelevant_control(metrics), 123, 40
            )
            arm("NEGATIVE CONTROL (live metrics): plausible-irrelevant dilution is rejected by enforce gate",
                live_pi.get("failed_count", 0) > 0
                and any(f["check"] == "real_corpus_pack_relevance_survival"
                        for f in live_pi.get("failures", [])))
            negative_exit, neg_summary = run_control("--negative-control")
            arm(f"NEGATIVE CONTROL: an un-imported store exits with the harness code "
                f"(got {negative_exit})", negative_exit == 2)
            arm(f"NEGATIVE CONTROL: it reports a harness error, not recall 0.0: "
                f"{str(neg_summary.get('harness_error'))[:60]}",
                "must not be empty" in str(neg_summary.get("harness_error")))
        else:
            print("END-TO-END controls SKIPPED (no --ee); arms above are binary-free.")
    finally:
        if keep:
            print(f"Self-test artifacts retained: {scratch}")
        else:
            shutil.rmtree(scratch, ignore_errors=True)

    print(f"\n{checked - len(failures)}/{checked} arms ok")
    if failures:
        print("FAILED arms:")
        for label in failures:
            print(f"  - {label}")
        print("EE_REAL_CORPUS_SELF_TEST_RC=1")
        return 1
    print("EE_REAL_CORPUS_SELF_TEST_RC=0")
    return 0


if __name__ == "__main__":
    sys.exit(main())
