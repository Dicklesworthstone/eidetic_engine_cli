"""Capture and replay the release probe's cross-process pack regression."""

import argparse
from collections import Counter, defaultdict
from concurrent.futures import ThreadPoolExecutor
from datetime import datetime, timedelta, timezone
from hashlib import sha256
import json
import math
import os
from pathlib import Path
import shutil
import stat
import subprocess
import sys
import threading
import time


STAGE = "pack_near_tie_determinism"
MODEL = "potion-multilingual-128M"
QUERY = "release artifact checksum"
EXPIRY_QUERY = "Lifecycle check for the sentinel compass."
PHRASES = (
    "review audit ledger", "validate quarantined evidence", "inspect native packaging",
    "compare build manifests", "archive compiler provenance", "check signing attestations",
    "review dependency changes", "verify metadata inventory", "reconcile published filenames",
    "approve prepared installers", "check artifact schemas", "confirm platform coverage",
    "analyze installed components", "retain migration history", "record test provenance",
    "confirm snapshot ownership", "record benchmark output", "capture rollback instructions",
    "check connectivity baselines", "verify inventory completeness", "review reproducibility notes",
)
MODES = {
    "instant": ("--speed", "instant"),
    "hybrid": ("--speed", "default", "--source-mode", "hybrid", "--strict-source-mode"),
}
SERIAL = 8
PARALLEL = 4
RUNS = SERIAL + PARALLEL


def file_hash(path):
    digest = sha256()
    with path.open("rb") as source:
        for chunk in iter(lambda: source.read(1 << 20), b""):
            digest.update(chunk)
    return digest.hexdigest()


def utc_now():
    return datetime.now(timezone.utc).replace(microsecond=0)


def require(condition, message):
    if not condition:
        raise ValueError(message)


def evidence_json(raw):
    def unique(fields):
        value = dict(fields)
        require(len(value) == len(fields), "duplicate near-tie JSON field")
        return value

    def reject_number(_):
        raise ValueError("invalid near-tie number")

    return json.loads(raw, object_pairs_hook=unique, parse_constant=reject_number)


def write_json(path, value):
    with path.open("x", encoding="utf-8") as out:
        json.dump(value, out, sort_keys=True)
        out.write("\n")


def capture_path(path):
    # Check each component before mkdir or resolve can follow a stale link
    # into another tree. Match the system aliases allowed by ee_storage_root.
    # Keep '..' until after checking its predecessors, including a link
    # immediately before '..'. Plain relative output paths remain usable.
    path = Path.cwd() / path
    for component in (*reversed(path.parents), path):
        if not component.is_symlink():
            continue
        if (sys.platform == "darwin" and component in (Path("/tmp"), Path("/var"))
                and component.resolve() == Path("/private") / component.name):
            continue
        raise ValueError("linked capture directory")
    resolved = path.resolve()
    require(resolved != Path(resolved.anchor), "invalid capture directory")
    return resolved


def check_model_paths(cache, *destinations):
    # Check before even creating the work tree. A capture directory inside
    # the input would otherwise be copied along with the model it is grading.
    require(not (cache / MODEL).is_symlink(), "invalid near-tie model directory")
    cache = cache.resolve()
    for path in destinations:
        path = path.resolve()
        # On a case-insensitive volume different spellings can name one cache.
        inside = path.is_relative_to(cache) or (cache.exists() and any(
            parent.exists() and parent.samefile(cache) for parent in (path, *path.parents)
        ))
        require(not inside, "choose probe destinations outside the model cache")


def check_model_tree(root, *, private=False):
    # Check both ends of a non-following copy. iterdir propagates I/O errors.
    pending = [root]
    while pending:
        path = pending.pop()
        info = path.lstat()
        require(not stat.S_ISLNK(info.st_mode), "linked near-tie model entry")
        if stat.S_ISDIR(info.st_mode):
            pending.extend(path.iterdir())
            mode = 0o700
        else:
            require(path != root and stat.S_ISREG(info.st_mode), "invalid near-tie model entry")
            require(not private or info.st_nlink == 1, "shared near-tie model file")
            mode = 0o600
        if private and stat.S_IMODE(info.st_mode) != mode:
            # 'model fetch' refreshes its receipt even with downloads off.
            path.chmod(mode)


def copy_model(cache, destination):
    check_model_paths(cache, destination)
    source = cache.resolve() / MODEL
    target = destination / MODEL
    check_model_tree(source)
    require(not target.exists() and not target.is_symlink(), "model destination already exists")
    destination.mkdir(parents=True, exist_ok=True, mode=0o700)
    # Clone on APFS and reflink-capable Linux filesystems. Never retry into
    # a partially populated tree if cp failed partway through the model.
    cp = shutil.which("cp", path=os.defpath)
    copied = False
    if cp and sys.platform in ("darwin", "linux"):
        flag = "-c" if sys.platform == "darwin" else "--reflink=auto"
        result = subprocess.run([cp, "-RP", flag, source, target], stderr=subprocess.PIPE, timeout=420)
        copied = result.returncode == 0
        if not copied and (target.exists() or target.is_symlink()):
            raise OSError(result.stderr.decode(errors="replace").strip() or "partial model copy")
    if not copied:
        # Some Linux systems ship cp without --reflink.
        shutil.copytree(source, target, symlinks=True)
    check_model_tree(target, private=True)


def capture_environment(root, model_cache):
    # The capture command is also invoked directly. --workspace alone does
    # not override EE_DATABASE_PATH, the index or user-level configuration.
    root.mkdir(mode=0o700)
    env = {"PATH": os.defpath, "EE_EMBED_DOWNLOAD": "off", "EE_NO_COLOR": "1",
           "EE_WORKSPACE_REGISTRY": str(root / "workspace-registry.json")}
    for key in ("SYSTEMROOT", "WINDIR"):
        if key in os.environ:
            env[key] = os.environ[key]
    for key in ("HOME", "XDG_DATA_HOME", "XDG_CONFIG_HOME", "XDG_CACHE_HOME",
                "XDG_STATE_HOME", "XDG_RUNTIME_DIR", "TMPDIR"):
        directory = root / key
        directory.mkdir(mode=0o700)
        env[key] = str(directory)
    env.update(USERPROFILE=env["HOME"], TMP=env["TMPDIR"], TEMP=env["TMPDIR"])
    # Linux can otherwise select shared memory ahead of the private TMPDIR.
    env["EE_L2_PACK_CACHE_DIR"] = str(root / "XDG_CACHE_HOME" / "ee" / "pack-l2")

    if model_cache is not None:
        copy_model(model_cache, Path(env["XDG_DATA_HOME"]) / "ee" / "models")
    return env


class Capture:
    def __init__(self, binary, work, captures, model_cache=None):
        self.binary = binary.resolve(strict=True)
        work = capture_path(work)
        self.captures = capture_path(captures)
        if model_cache is not None:
            check_model_paths(model_cache, work, self.captures)
            check_model_tree(model_cache / MODEL)
        self.workspace = work / "workspace"
        self.index = work / "index"
        runtime = work / "runtime"
        require(not self.captures.exists() and not work.is_relative_to(self.captures),
                "choose a fresh capture directory")
        for directory in (self.workspace, self.index, runtime):
            require(not directory.exists() and not directory.is_symlink()
                    and not self.captures.is_relative_to(directory), "choose a fresh work directory")
        self.workspace.mkdir(mode=0o700, parents=True)
        self.index.mkdir(mode=0o700)
        self.captures.mkdir(mode=0o700, parents=True)
        self.env = capture_environment(runtime, model_cache)
        self.event_lock = threading.Lock()

    def event(self, kind, fields, **details):
        row = {
            "schema": "ee.test_event.v1",
            "ts": datetime.now(timezone.utc).isoformat(),
            "test_id": STAGE,
            "kind": kind,
            "fields": fields,
            **details,
        }
        with self.event_lock, (self.captures / "events.jsonl").open("a", encoding="utf-8") as out:
            out.write(json.dumps(row, sort_keys=True) + "\n")

    def run(self, label, *args, timeout=180):
        command = [str(self.binary), "--json", "--workspace", str(self.workspace), *args]
        out = self.captures / f"{label}.json"
        err = self.captures / f"{label}.stderr"
        start = time.monotonic()
        with out.open("xb") as stdout, err.open("xb") as stderr:
            with subprocess.Popen(command, cwd=self.workspace, env=self.env,
                                  stdout=stdout, stderr=stderr) as child:
                fields = {"label": label, "pid": child.pid}
                try:
                    self.event("command_start", fields, command="ee", args=args)
                    code = child.wait(timeout=timeout)
                except BaseException:
                    child.kill()
                    raise
        self.event("command_end", fields, exit_code=code,
                   elapsed_ms=round((time.monotonic() - start) * 1000),
                   stdout_hash="sha256:" + file_hash(out),
                   stderr_hash="sha256:" + file_hash(err))
        return response(out, code)

    def pack(self, label, mode, query=QUERY, as_of=None, performance=False):
        args = ["pack", query, "--index-dir", str(self.index), "--read-only",
                "--no-lens", "--max-tokens", "420", "--candidate-pool", "40", *MODES[mode]]
        if as_of is not None:
            args.extend(("--as-of", as_of.isoformat()))
        if performance:
            args.append("--explain-performance")
        return self.run(label, *args)

    def state(self, label):
        status = self.run(label, "index", "status", "--index-dir", str(self.index))
        require(status["health"] == "ready" and status["dbGeneration"] == status["indexGeneration"],
                f"{label} requires the published index to match the store")
        source = self.workspace / ".ee" / "ee.db"
        require(source.is_file(), "pack workspace database is missing")
        files = [source, source.with_name("ee.db-wal"), *sorted(self.index.rglob("*"))]
        self.record(f"{label}-files",
                    {str(path.relative_to(self.workspace.parent)): file_hash(path)
                     for path in files if path.is_file()})

    def record(self, label, value):
        target = self.captures / f"{label}.json"
        write_json(target, value)
        self.event("note", {"label": label, "sha256": file_hash(target)})

    def execute(self):
        self.run("version", "version")
        self.run("init", "init")
        self.run("model", "model", "fetch", "embedding-default", timeout=420)
        expiry = utc_now() + timedelta(minutes=20)

        def seed(item):
            n, phrase = item
            return self.run(f"seed-{n}", "remember",
                            f"Verify the release artifact checksum, then {phrase} before handoff.",
                            "--level", "procedural", "--kind", "rule", "--defer-index",
                            "--no-auto-link")

        seeds = list(enumerate(PHRASES))
        for item in seeds[:-3]:
            seed(item)
        with ThreadPoolExecutor(max_workers=3) as writers:
            list(writers.map(seed, seeds[-3:]))
        self.run("seed-expiry", "remember", EXPIRY_QUERY, "--valid-to", expiry.isoformat(),
                 "--level", "procedural", "--kind", "rule", "--defer-index", "--no-auto-link")
        self.run("rebuild", "index", "rebuild", "--index-dir", str(self.index), timeout=420)
        for mode, options in MODES.items():
            self.run(f"{mode}-search", "search", QUERY, "--index-dir", str(self.index),
                     "--limit", "40", *options)
            self.pack(f"{mode}-route", mode, performance=True)
        self.state("before")
        reference = utc_now()
        self.record("input", {
            "binarySha256": file_hash(self.binary), "reference": reference.isoformat(),
            "expiry": expiry.isoformat(), "query": QUERY, "maxTokens": 420, "candidatePool": 40,
        })
        for mode in MODES:
            for n in range(SERIAL):
                self.pack(f"{mode}-live-{n}", mode)
                self.pack(f"{mode}-historical-{n}", mode, as_of=reference)
        # Force the concurrent live cohort into a later reference minute.
        time.sleep(60 - int(time.time()) % 60)
        with ThreadPoolExecutor(max_workers=PARALLEL) as readers:
            for mode in MODES:
                for form, as_of in (("live", None), ("historical", reference)):
                    list(readers.map(
                        lambda n: self.pack(f"{mode}-{form}-{n}", mode, as_of=as_of),
                        range(SERIAL, RUNS),
                    ))
        for mode in MODES:
            self.pack(f"{mode}-before-expiry", mode, EXPIRY_QUERY, expiry - timedelta(seconds=1))
            self.pack(f"{mode}-after-expiry", mode, EXPIRY_QUERY, expiry + timedelta(seconds=1))
        self.state("after")


def response(path, code, raw=None):
    envelope = evidence_json(path.read_bytes() if raw is None else raw)
    schema = "ee.explain.performance.v1" if path.stem.endswith("-route") else "ee.response.v2"
    require(code == 0 and envelope.get("schema") == schema
            and envelope.get("success") is True, f"{path.stem} failed (exit {code})")
    return envelope["data"]


def selection(report, scores=True):
    fields = ("memoryId", "section", "why", "provenance")
    if scores:
        fields += ("scores",)
    return {
        "items": [tuple(row[field] for field in fields) for row in report["items"]],
        "hash": report["hash"], "omissions": report["skipped"], "text": report["text"],
    }


def distinct(values):
    return len({json.dumps(value, sort_keys=True) for value in values})


def grade(captures, *, require_complete=True):
    require(not captures.is_symlink() and captures.is_dir(), "invalid near-tie directory")
    files = set()
    for path in captures.iterdir():
        require(not path.is_symlink() and path.is_file(), "unexpected near-tie file type")
        files.add(path.name)
    events = {}
    activity = []
    snapshots = {}
    started = {}
    processes = {}
    terminal = None
    for encoded in (captures / "events.jsonl").read_text().splitlines():
        event = evidence_json(encoded)
        require(terminal is None, "events after terminal near-tie assertion")
        require(event["schema"] == "ee.test_event.v1" and event["test_id"] == STAGE,
                "unexpected near-tie event")
        row, kind = event["fields"], event["kind"]
        label = row["label"]
        if kind == "command_start":
            require(label not in started, f"duplicate start for {label}")
            # Deterministic stdout can legitimately repeat byte for byte.
            # It is the process observation that must be independent.
            pid = row.get("pid")
            require(type(pid) is int and pid > 0 and pid not in processes,
                    f"missing or repeated process for {label}")
            processes[pid] = label
            require(event["command"] == "ee" and isinstance(event["args"], list)
                    and event["args"], f"invalid command for {label}")
            started[label] = event["args"]
            activity.append((label, kind))
        elif kind == "command_end":
            require(label in started, f"missing start for {label}")
            require(type(row.get("pid")) is int and processes.get(row["pid"]) == label,
                    f"process mismatch for {label}")
            require(type(event["exit_code"]) is int, "invalid command exit")
            require(label not in events, f"duplicate capture {label}")
            events[label] = event
            activity.append((label, kind))
        elif kind == "note":
            require(label not in snapshots, f"duplicate snapshot {label}")
            snapshots[label] = row["sha256"]
        elif kind in ("assert_ok", "assert_fail"):
            terminal = (kind, row)
        else:
            raise ValueError("failed or unknown near-tie event")

    consumed = set()

    def read(label, args):
        require(started[label] == args, f"unexpected command for {label}")
        consumed.add(label)
        event = events[label]
        path = captures / f"{label}.json"
        raw = path.read_bytes()
        require("sha256:" + sha256(raw).hexdigest() == event["stdout_hash"],
                f"stdout digest mismatch for {label}")
        require("sha256:" + file_hash(captures / f"{label}.stderr") == event["stderr_hash"],
                f"stderr digest mismatch for {label}")
        return response(path, event["exit_code"], raw)

    def snapshot(label):
        path = captures / f"{label}.json"
        raw = path.read_bytes()
        require(sha256(raw).hexdigest() == snapshots[label], f"snapshot digest mismatch for {label}")
        return evidence_json(raw)

    def concurrent_reads(mode, form):
        parallel = {f"{mode}-{form}-{n}" for n in range(SERIAL, RUNS)}
        active = set()
        max_active = 0
        for label, kind in activity:
            if label in parallel:
                if kind == "command_start":
                    require(label not in active, f"duplicate start for {label}")
                    active.add(label)
                    max_active = max(max_active, len(active))
                else:
                    require(label in active, f"missing start for {label}")
                    active.remove(label)
        require(not active, "concurrent pack did not report completion")
        return max_active

    inputs = snapshot("input")
    require((inputs["query"], inputs["maxTokens"], inputs["candidatePool"]) == (QUERY, 420, 40),
            "pack query or budget changed")
    version = read("version", ["version"])
    read("init", ["init"])
    read("model", ["model", "fetch", "embedding-default"])
    rebuild = started["rebuild"]
    require(len(rebuild) == 4 and rebuild[:3] == ["index", "rebuild", "--index-dir"]
            and isinstance(rebuild[3], str) and rebuild[3], "missing near-tie index identity")
    read("rebuild", rebuild)
    index = ["--index-dir", rebuild[3]]
    remember = ["--level", "procedural", "--kind", "rule", "--defer-index", "--no-auto-link"]
    corpus = {
        read(f"seed-{n}", ["remember",
                           f"Verify the release artifact checksum, then {phrase} before handoff.",
                           *remember])["memoryId"]
        for n, phrase in enumerate(PHRASES)
    }
    require(len(corpus) == len(PHRASES), "near-tie corpus did not persist distinct IDs")
    expires = datetime.fromisoformat(inputs["expiry"])
    reference = datetime.fromisoformat(inputs["reference"])
    require(expires.tzinfo and reference.tzinfo and expires > reference,
            "invalid near-tie expiry clock")
    expiry = read("seed-expiry", ["remember", EXPIRY_QUERY, "--valid-to",
                                  inputs["expiry"], *remember])["memoryId"]
    require(expiry not in corpus, "expiry control reused a near-tie memory")
    before = read("before", ["index", "status", *index])
    after = read("after", ["index", "status", *index])
    files_before = snapshot("before-files")
    files_after = snapshot("after-files")
    durable_source = (before["health"] == after["health"] == "ready"
                      and before["dbGeneration"] == before["indexGeneration"]
                      == after["dbGeneration"] == after["indexGeneration"]
                      and bool(files_before) and files_before == files_after)
    results = {}
    for mode in MODES:
        search = read(f"{mode}-search", ["search", QUERY, *index, "--limit", "40", *MODES[mode]])
        pack_args = [*index, "--read-only", "--no-lens", "--max-tokens", "420",
                     "--candidate-pool", "40", *MODES[mode]]
        route = read(f"{mode}-route", ["pack", QUERY, *pack_args, "--explain-performance"])["search"]
        require(len({item["docId"] for item in search["results"]}) == len(search["results"]),
                "duplicate result cannot supply a lexical tie")
        lexical = Counter([item["lexicalScore"] for item in search["results"]
                           if item["docId"] in corpus and item.get("lexicalScore") is not None])
        require(all(type(score) in (int, float) and math.isfinite(score) for score in lexical),
                "invalid lexical score")
        source_counts = route["metrics"]["sourceCounts"]
        if mode == "instant":
            route_valid = route["usesEmbeddings"] is False and source_counts.get("lexical", 0) >= 10
        else:
            route_valid = (route["usesEmbeddings"] is True and route["embedBackend"] == "neural_local"
                           and source_counts.get("hybrid", 0) >= 10
                           and search["metrics"]["sourceModeApplied"] == "hybrid")

        def packs(form):
            rows = []
            for n in range(RUNS):
                label = f"{mode}-{form}-{n}"
                expected = ["pack", QUERY, *pack_args]
                if form == "historical":
                    expected.extend(["--as-of", inputs["reference"]])
                rows.append(read(label, expected))
            return rows

        live = packs("live")
        historical = packs("historical")
        require(all((row["request"]["query"], row["request"]["maxTokens"],
                     row["request"]["candidatePool"]) == (QUERY, 420, 40)
                    for row in live + historical), f"{mode} pack request changed")
        cohorts = defaultdict(list)
        for result in live:
            cohorts[result["request"].get("recencyReferenceUnixMinute")].append(result["pack"])
        fixed_minutes = {result["request"].get("recencyReferenceUnixMinute") for result in historical}
        fixed_vectors = distinct([selection(result["pack"]) for result in historical])
        same_minute_vectors = max(distinct([selection(pack) for pack in cohort])
                                  for cohort in cohorts.values())
        live_vectors = distinct([selection(result["pack"], scores=False) for result in live])
        solid_fixture = True
        for row in live + historical:
            pack = row["pack"]
            items = pack["items"]
            selected = {item["memoryId"] for item in items}
            if (not pack["skipped"] or not pack["text"] or len(items) < 2
                    or len(selected) != len(items) or not selected <= corpus
                    or any(item["section"] != "procedural_rules" for item in items)):
                solid_fixture = False
        expiry_args = ["pack", EXPIRY_QUERY, *pack_args, "--as-of"]
        unexpired = read(f"{mode}-before-expiry",
                         [*expiry_args, (expires - timedelta(seconds=1)).isoformat()])["pack"]
        expired = read(f"{mode}-after-expiry",
                       [*expiry_args, (expires + timedelta(seconds=1)).isoformat()])["pack"]
        expiry_changed = (expiry in {item["memoryId"] for item in unexpired["items"]}
                          and expiry not in {item["memoryId"] for item in expired["items"]}
                          and unexpired["hash"] != expired["hash"])
        max_tie = max(lexical.values(), default=0)
        parallel_live = concurrent_reads(mode, "live")
        parallel_historical = concurrent_reads(mode, "historical")
        valid_clocks = (None not in cohorts and len(cohorts) >= 2
                        and max(map(len, cohorts.values())) >= 2
                        and fixed_minutes == {int(reference.timestamp()) // 60})
        results[mode] = {
            "pass": bool(route_valid and solid_fixture and max_tie >= 10 and valid_clocks
                         and 2 <= parallel_live <= PARALLEL and 2 <= parallel_historical <= PARALLEL
                         and expiry_changed and fixed_vectors == same_minute_vectors == live_vectors == 1),
            "routeVerified": bool(route_valid), "fixtureVerified": solid_fixture,
            "maxLexicalTie": max_tie, "expiryChangedSelection": expiry_changed,
            "clockControlsPassed": valid_clocks, "liveCohorts": sorted(map(len, cohorts.values())),
            "liveProcesses": RUNS, "historicalProcesses": RUNS, "parallelLimit": PARALLEL,
            "maxConcurrentLive": parallel_live, "maxConcurrentHistorical": parallel_historical,
            "durableLiveVectors": live_vectors, "maxVectorsWithinLiveCohort": same_minute_vectors,
            "historicalVectors": fixed_vectors,
        }
    require(started.keys() == events.keys() == consumed, "incomplete or extra near-tie command")
    require(snapshots.keys() == {"before-files", "after-files", "input"},
            "incomplete or extra near-tie snapshot")
    if require_complete:
        expected_files = {"events.jsonl"}
        expected_files.update({f"{label}.json" for label in snapshots})
        for label in consumed:
            expected_files.update((f"{label}.json", f"{label}.stderr"))
        require(files == expected_files, "incomplete or extra near-tie files")
    result = {
        "schema": "ee.release_pack_determinism.v1", "stage": STAGE,
        "pass": durable_source and all(mode["pass"] for mode in results.values()),
        "sourceCommit": version["source"]["gitCommit"], "binarySha256": inputs["binarySha256"],
        "targetTriple": version["build"]["targetTriple"], "version": version["version"],
        "gitDirty": version["source"]["gitDirty"],
        "durableSourceUnchanged": durable_source, "corpusCount": len(corpus), "modes": results,
    }
    if require_complete or terminal is not None:
        expected = ("assert_ok" if result["pass"] else "assert_fail",
                    {"label": STAGE, "expected": "pass", "actual": result})
        require(json.dumps(terminal, sort_keys=True) == json.dumps(expected, sort_keys=True),
                "missing or inconsistent terminal near-tie assertion")
    return result


class SinglePath(argparse.Action):
    def __call__(self, parser, namespace, values, option_string=None):
        if getattr(namespace, self.dest) is not None:
            parser.error(f"duplicate {option_string}")
        if not values:
            parser.error(f"{option_string} requires a non-empty path")
        setattr(namespace, self.dest, Path(values))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    modes = parser.add_subparsers(dest="action", required=True)
    run = modes.add_parser("capture", allow_abbrev=False)
    run.add_argument("--binary", action=SinglePath, required=True)
    run.add_argument("--work", action=SinglePath, required=True)
    run.add_argument("--captures", action=SinglePath, required=True)
    run.add_argument("--model-cache", action=SinglePath,
                     help="copy the offline Model2Vec model from this models directory into private storage")
    replay = modes.add_parser("grade", allow_abbrev=False)
    replay.add_argument("--captures", action=SinglePath, required=True)
    args = parser.parse_args()
    capture = None
    try:
        if args.action == "capture":
            capture = Capture(args.binary, args.work, args.captures, args.model_cache)
            capture.execute()
        # Only the writer lacks its own terminal assertion at this point.
        result = grade(capture.captures if capture else args.captures, require_complete=capture is None)
    except (OSError, ValueError, KeyError, TypeError, AttributeError, IndexError, OverflowError,
            subprocess.SubprocessError) as error:
        result = {"schema": "ee.release_pack_determinism.v1", "stage": STAGE,
                  "pass": False, "error": str(error)}
    if capture is not None:
        capture.event("assert_ok" if result["pass"] else "assert_fail",
                      {"label": STAGE, "expected": "pass", "actual": result})
        print(f"EE_PACK_DETERMINISM_RC={0 if result['pass'] else 1}", file=sys.stderr)
    print(json.dumps(result, sort_keys=True))
    return 0 if result["pass"] else 1


if __name__ == "__main__":
    sys.exit(main())
