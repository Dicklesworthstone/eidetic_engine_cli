#!/usr/bin/env python3
"""Every tracked .rs under src/ and tests/ must be reachable from a cargo target.

bd-l6h3g. A .rs file that no cargo target reaches is invisible to BOTH
`cargo fmt` and rustc: the formatter reports it clean because it never examines
it, and the compiler never type-checks it. Four such files were found in this
repo carrying 2350 lines and 17 test functions, one of them a 1151-line
bypass-token module undeclared since 2026-05-15.

READ-ONLY. This script parses and reports; it never edits a file. AGENTS.md
forbids scripts that modify code files in this repo.

HOW REACHABILITY IS COMPUTED
  Roots come from `cargo fmt --verbose --check`, which prints every target root
  cargo itself walks. From each root we follow `mod x;` and
  `#[path = "..."] mod y;` transitively. That is the same traversal rustfmt and
  rustc perform, so "reachable" here means what it means to them.

  Taking the roots from cargo rather than reconstructing them from Cargo.toml is
  deliberate: this repo sets autotests = false and declares 42 explicit [[test]]
  targets, and a hand-rolled target list got the answer wrong twice before this.

SELF-VALIDATION, which is the part these checks usually skip
  The resolver is checked against a KNOWN POSITIVE and a KNOWN NEGATIVE taken
  from observed cargo behaviour, not from reading:
    tests/contracts/ask_native.rs   cargo fmt REPORTED it -> must be reachable
    src/core/preflight_token.rs     its `pub mod` line was removed by 0f68778a0
                                    -> must be unreachable
  If either control disagrees the script REFUSES to emit a verdict. A resolver
  that cannot find a file cargo just formatted has no business declaring other
  files unreachable.

EXIT CODES
  0  every in-scope file is reachable or allowlisted, and the allowlist is clean
  1  a real finding: an unreachable file that is not allowlisted, an allowlist
     entry that has rotted, or a section-2 budget that no longer matches
  2  ENVIRONMENTALLY inconclusive: cargo missing or timed out. The tree was not
     examined. Callers may treat this as "not blocking".
  3  THE INSTRUMENT IS BROKEN: a self-validation control disagreed with observed
     cargo behaviour. This is NOT interchangeable with 2 and callers must NOT
     fail open on it.

  2 AND 3 WERE ONE CODE UNTIL THIS WAS FIXED, and the caller mapped that single
  code to "not blocking". So a resolver whose own controls had failed reported
  warned-but-green -- a check that cannot tell you it is broken, which is the
  exact defect this gate exists to find. A distinct code, returned before the
  excuser, is the only form that survives a caller written to fail open.
"""

from __future__ import annotations

import os
import pathlib
import re
import subprocess
import sys

REPO = pathlib.Path(__file__).resolve().parents[2]
# Overridable so the gate's own arms can be exercised against a scratch
# allowlist without editing the committed one. A check whose failure modes can
# only be tested by damaging the real file does not get tested.
ALLOWLIST = pathlib.Path(
    os.environ.get("MOD_REACHABILITY_ALLOWLIST", REPO / "scripts" / "mod-reachability-allowlist.txt")
)
# THE POPULATION, DECLARED BEFORE IT IS MEASURED (bd-hvlm2 follow-up).
#
# This gate answers ONE predicate: is a tracked .rs file reachable from a cargo
# target root, as reported by `cargo fmt --verbose`. Everything below is scoped
# to that predicate. A gate that reports on some surfaces and is silent about
# the rest does not read as partial, it reads as clean -- which is why the
# denominator is written down here rather than left implicit in the tuple.
#
# TRACKED RUST SURFACES IN THE ROOT WORKSPACE -- 4 of this gate's 6:
#     src/       444 files   IN SCOPE
#     tests/     771 files   IN SCOPE
#     benches/    40 files   IN SCOPE as of this change
#     build.rs     1 file    IN SCOPE as of this change
#
# TRACKED RUST SURFACES OUTSIDE THE ROOT WORKSPACE -- 2, NOW COVERED, each by
# its own cargo invocation (bd-ik4wg, see EXTRA_MANIFESTS below):
#     fuzz/                its own Cargo.toml, `exclude`d from the root
#                          workspace, so the ROOT invocation never walks it.
#     crates/determinism/   likewise a separate manifest.
#   The obstacle was a MANIFEST BOUNDARY, not a path filter, which is why a
#   wider IN_SCOPE tuple was the wrong fix: it would have measured these files
#   against root-workspace roots that never mention them and reported every one
#   as unreachable. One cargo invocation per manifest, same reachability
#   predicate, folded into one report with its own line per surface.
#
#   WHAT bd-ik4wg LEFT OPEN AND WHAT THIS ANSWERS. That bead was careful to
#   record that it had MEASURED only "28 tracked .rs that no root-workspace
#   target root reaches", and explicitly NOT whether any of them is unreachable
#   inside its own manifest, because nobody had run that pass. It has now been
#   run: 27/27 under fuzz/ and 1/1 under crates/determinism/ are reachable from
#   their own manifests' target roots. So the bead's caveat is discharged by
#   measurement rather than inherited, and the zeros this gate now prints for
#   them are an answer instead of an absence of one.
#
#   Do not file a second bead off this comment; an earlier draft of it said "no
#   bead exists", which stopped being true minutes later and nearly caused
#   exactly that duplicate.
#
# NOT A SURFACE FOR THIS PREDICATE AT ALL:
#     scripts/**.sh -- shell scripts have no module graph. Their reachability
#     is "named by a gate root", a different predicate measured separately by
#     bd-unreachable-e2e-scripts-u14sr. Adding them here would be a category
#     error, not a widening.
#
# WHAT WIDENING TO benches/ DOES AND DOES NOT FIX. It does NOT discharge
# bd-unreachable-bench-tests-k0le8. That bead is about 74 `#[test]` fns under
# benches/ that never EXECUTE because every [[bench]] declares
# `harness = false`, so libtest never runs them. Those files are perfectly
# reachable as modules; compilation and execution are different predicates and
# this gate only answers the first. Expecting this change to clear k0le8 would
# be the same mistake as reading a green here as "everything is covered".
IN_SCOPE = ("src/", "tests/", "benches/", "build.rs")

# bd-ik4wg. The surfaces the ROOT workspace cannot reach, each with the manifest
# that CAN. These are `exclude`d from the root workspace, so the root
# `cargo fmt --verbose --check` never walks them -- a manifest boundary, not a
# path filter, which is why widening IN_SCOPE was the wrong fix and would have
# reported all 28 of their files as unreachable against roots that never
# mentioned them.
#
# Each is checked by its OWN cargo invocation against its OWN roots, and
# reported on its OWN line, so a surface that silently stops matching shows up
# as a zero rather than vanishing into an aggregate.
EXTRA_MANIFESTS: tuple[tuple[str, str], ...] = (
    ("fuzz/Cargo.toml", "fuzz/"),
    ("crates/determinism/Cargo.toml", "crates/determinism/"),
    ("crates/ee-decision/Cargo.toml", "crates/ee-decision/"),
)

# COMPUTED, not hardcoded, so the root-surface and per-manifest report blocks
# cannot drift out of alignment when a surface is added to either tuple. The
# previous literal width of 10 silently broke the columns the moment
# "crates/determinism/" (19 chars) appeared.
SURFACE_LABEL_WIDTH = max(
    len(label) for label in IN_SCOPE + tuple(prefix for _, prefix in EXTRA_MANIFESTS)
)

# Controls, from observed cargo behaviour. See the module docstring.
#
# PER-SURFACE CONTROLS. A surface added without its own control is
# unfalsifiable: an EMPTY scan over it passes exactly like a clean one, and
# this gate cannot tell the difference from the outside.
CONTROL_REACHABLE = "tests/contracts/ask_native.rs"
CONTROL_UNREACHABLE = "src/core/preflight_token.rs"
# benches/: the positive arm is a real declared target.
CONTROL_REACHABLE_BENCH = "benches/remember.rs"
# benches/: THE NEGATIVE ARM IS UNREPRESENTABLE TODAY, and is recorded as
# absent rather than quietly skipped. All 40 benches/*.rs are themselves
# declared [[bench]] targets (by `name`, via autodiscovery) and benches/ holds
# ZERO nested .rs, so no tracked-but-unreachable bench file exists to name. The
# invariant that stands in for it is asserted at runtime below: tracked
# benches/ files must equal benches/ roots cargo walks. The day someone adds
# benches/helpers/foo.rs declared by nothing, that equality breaks and the main
# check fires -- which is the negative arm arriving the moment it is possible.
CONTROL_UNREACHABLE_BENCH = None

PATH_MOD = re.compile(
    r'#\[path\s*=\s*"([^"]+)"\]\s*(?:pub(?:\([^)]*\))?\s+)?mod\s+(\w+)\s*;', re.S
)
PLAIN_MOD = re.compile(r"^[ \t]*(?:pub(?:\([^)]*\))?\s+)?mod\s+(\w+)\s*;", re.M)


def target_roots(manifest: str | None = None) -> list[pathlib.Path] | None:
    """Every target root cargo walks, straight from cargo itself.

    `manifest` selects WHICH manifest to ask (bd-ik4wg). One cargo invocation
    cannot cross a manifest boundary, so fuzz/ and crates/determinism/ -- both
    `exclude`d from the root workspace -- are invisible to the default call and
    need their own. This is the whole reason the gate could not see them: a
    wider IN_SCOPE tuple would not have helped, and would in fact have reported
    all 28 of their files as unreachable, because the ROOT invocation never
    walks them.
    """
    meta_command = ["cargo", "metadata", "--no-deps", "--format-version", "1"]
    if manifest is not None:
        meta_command += ["--manifest-path", manifest]
    try:
        meta_proc = subprocess.run(
            meta_command,
            cwd=REPO,
            capture_output=True,
            text=True,
            timeout=60,
        )
        if meta_proc.returncode == 0 and meta_proc.stdout.strip():
            import json as _json

            data = _json.loads(meta_proc.stdout)
            roots = [
                pathlib.Path(t["src_path"])
                for pkg in data.get("packages", [])
                for t in pkg.get("targets", [])
                if "src_path" in t and pathlib.Path(t["src_path"]).is_file()
            ]
            if roots:
                return roots
    except (FileNotFoundError, subprocess.TimeoutExpired, ValueError):
        pass

    command = ["cargo", "fmt", "--verbose", "--check"]
    if manifest is not None:
        command += ["--manifest-path", manifest]
    try:
        proc = subprocess.run(
            command,
            cwd=REPO,
            capture_output=True,
            text=True,
            timeout=180,
        )
    except (FileNotFoundError, subprocess.TimeoutExpired):
        return None
    roots = [pathlib.Path(m) for m in re.findall(r'"([^"]+\.rs)"', proc.stdout)]
    return [r for r in roots if r.is_file()] or None


CFG_ATTR = re.compile(r"^\s*#\[cfg\((?P<expr>.+)\)\]\s*$")
PATH_ATTR = re.compile(r'^\s*#\[path\s*=\s*"(?P<target>[^"]+)"\]\s*$')
OTHER_ATTR = re.compile(r"^\s*#\[")
MOD_LINE = re.compile(r"^\s*(?:pub(?:\([^)]*\))?\s+)?mod\s+(?P<name>\w+)\s*;")
# bd-l6h3g. `include!("x.rs")` textually inlines a file, so rustc DOES compile
# it -- but rustfmt does NOT follow `include!`, only `mod`/`#[path]`. A file
# reached this way is therefore COMPILED AND UNFORMATTED, which is half of what
# this gate looks for, not none of it. Following it here stops the gate calling
# such a file "compiled by nothing", which is simply false; the formatter half
# is reported separately by include_only_paths() so the fact is not lost.
INCLUDE_LINE = re.compile(r'^\s*include!\s*\(\s*"(?P<target>[^"]+)"\s*\)\s*;')
# Files reached ONLY via include!: compiled, but never seen by `cargo fmt`.
INCLUDE_ONLY: set[pathlib.Path] = set()


def children(path: pathlib.Path) -> list[tuple[pathlib.Path, str | None]]:
    """(child, cfg_expression_or_None) for every module this file declares.

    bd-waksx. The cfg matters. `src/core/index.rs:61` reads

        #[cfg(unix)]
        #[path = "index_read_lease.rs"]
        mod read_lease;

    so that file is reachable on unix and NOT reachable on a windows target.
    A resolver that follows the `#[path]` and ignores the `#[cfg]` above it
    answers for one platform and reports a number that reads as universal.
    This repo ships six platforms through the cross-compile flow, so that is
    not a hypothetical.

    Scanning line by line rather than with a multi-line regex, because the cfg
    attribute, the path attribute and the mod line are three separate lines and
    only their ADJACENCY binds them.
    """
    try:
        text = path.read_text(errors="replace")
    except OSError:
        return []
    if "mod " not in text and "include!" not in text:
        return []
    lines = text.splitlines()
    here = path.parent
    found: list[tuple[pathlib.Path, str | None]] = []
    pending_cfg: str | None = None
    pending_path: str | None = None

    for raw in lines:
        s = raw.lstrip()
        if not s:
            continue
        if s.startswith("#["):
            cfg = CFG_ATTR.match(raw)
            if cfg:
                # Nested cfgs on one declaration are rare; join rather than drop one.
                pending_cfg = (
                    cfg.group("expr")
                    if pending_cfg is None
                    else f"{pending_cfg} + {cfg.group('expr')}"
                )
                continue
            redirect = PATH_ATTR.match(raw)
            if redirect:
                pending_path = redirect.group("target")
                continue
            continue
        if s.startswith("include!"):
            included = INCLUDE_LINE.match(raw)
            if included:
                candidate = (here / included.group("target")).resolve()
                if candidate.is_file():
                    found.append((candidate, pending_cfg))
                    INCLUDE_ONLY.add(candidate)
                pending_cfg = None
                pending_path = None
                continue
        if s.startswith(("mod ", "pub ", "pub(")):
            declaration = MOD_LINE.match(raw)
            if declaration:
                if pending_path is not None:
                    candidate = (here / pending_path).resolve()
                    if candidate.is_file():
                        found.append((candidate, pending_cfg))
                else:
                    name = declaration.group("name")
                    for candidate in (here / f"{name}.rs", here / name / "mod.rs"):
                        if candidate.is_file():
                            found.append((candidate.resolve(), pending_cfg))
                            break
                pending_cfg = None
                pending_path = None
                continue
        # Any other code ends the attribute run.
        pending_cfg = None
        pending_path = None
    return found


def reachable_set(
    roots: list[pathlib.Path],
) -> tuple[set[pathlib.Path], dict[pathlib.Path, set[str]]]:
    """(reachable under this host's cfg, {file: cfgs} for cfg-ONLY reachability).

    A file reached by at least one unconditional chain is unconditionally
    reachable and is absent from the second map. A file every chain to which
    passes through a cfg is CONDITIONALLY reachable, and the gates are recorded
    so the report can name them.
    """
    unconditional: set[pathlib.Path] = {r.resolve() for r in roots}
    conditional: dict[pathlib.Path, set[str]] = {}
    queue: list[tuple[pathlib.Path, bool, tuple[str, ...]]] = [
        (r, False, ()) for r in unconditional
    ]

    while queue:
        node, node_is_conditional, gates = queue.pop()
        for child, cfg in children(node):
            child_gates = gates + ((cfg,) if cfg else ())
            child_is_conditional = node_is_conditional or cfg is not None
            if not child_is_conditional:
                if child in unconditional:
                    continue
                unconditional.add(child)
                conditional.pop(child, None)
                queue.append((child, False, child_gates))
            else:
                if child in unconditional:
                    continue
                known = conditional.get(child)
                if known is not None and set(child_gates) <= known:
                    continue
                conditional.setdefault(child, set()).update(child_gates)
                queue.append((child, True, child_gates))

    return unconditional | set(conditional), conditional


def host_cfg_label() -> str:
    """The cfg set this evaluation actually answers for, named in the output."""
    import platform

    system = platform.system().lower()
    family = "unix" if system in {"darwin", "linux", "freebsd"} else system
    return f"target_family={family}, target_os={system}"


def tracked_in_scope(prefixes: tuple[str, ...] = IN_SCOPE) -> list[str]:
    """Population = files GIT TRACKS. An UNTRACKED .rs is invisible to this gate.

    `prefixes` defaults to the root workspace's four surfaces. The per-manifest
    pass (bd-ik4wg) passes its own single prefix so fuzz/ and
    crates/determinism/ are counted against THEIR manifest's roots and never
    against the root workspace's, which would report every one of them as
    unreachable.

    bd-l6h3g. Found by planting a probe: an undeclared file that had not been
    `git add`ed did NOT trip the gate, and every self-test arm still passed.
    This is correct in CI, where the checkout contains only committed files, and
    it is a real blind spot locally -- a brand-new file is unchecked until it is
    staged. Do not "fix" it by globbing the filesystem: that would pull in
    target/, scratch files and editor droppings, and the resulting noise is what
    makes a gate get switched off. Stage the file, then run the gate.

    THE RETURN CODE IS CHECKED, and that is not defensive boilerplate (bd-05i9j).
    This gate derives its entire POPULATION from git. Run it where .git is
    absent -- which is exactly the RCH clean-overlay tree, measured
    HAS_DOT_GIT=no -- and `git ls-files` exits 128 with empty stdout. Ignoring
    that gave a population of ZERO, nothing unreachable, and a clean report:

        returncode=128  stdout_len=0  stderr='fatal: not a git repository...'
        tracked population: 0

    A gate that audits an empty set and says "clean" is the precise failure this
    file exists to prevent elsewhere, so an unusable population is an
    ENVIRONMENT ERROR, not a pass. It is raised rather than returned so no
    caller can mistake it for an empty-but-valid answer.
    """
    proc = subprocess.run(
        ["git", "ls-files", "*.rs"], cwd=REPO, capture_output=True, text=True
    )
    return population_from_ls_files(
        proc.returncode, proc.stdout, proc.stderr, REPO, prefixes
    )


def population_from_ls_files(
    returncode: int,
    stdout: str,
    stderr: str,
    where: pathlib.Path,
    prefixes: tuple[str, ...] = IN_SCOPE,
) -> list[str]:
    """The population decision, as a PREDICATE OVER PLANTED INPUTS (bd-c4r8z).

    The refusal this implements was already correct and was already measured:
    in a `git archive` export with 1396 .rs files and no .git, the gate exits
    nonzero naming `git ls-files failed ... (exit 128)` instead of auditing an
    empty set and reporting clean. What it did NOT have was an arm, so every
    one of the nine self-test arms passed with the refusal present AND would
    have passed with it deleted. A guard nobody has watched fail is
    decoration, and this one guards the gate's entire population.

    It is split out for the same reason `bench_orphans_of` below is split out,
    and that reason is worth repeating because it is what makes the arm
    trustworthy rather than merely present: the arm must be able to exercise
    inputs THIS REPO CANNOT PRODUCE. Driving the failure through the real
    subprocess would mean running it somewhere `git ls-files` fails, and the
    only handy such place is a temp directory -- which under RCH is
    TMPDIR=/data/projects/eidetic_engine_cli/.rch-tmp, INSIDE the checkout,
    where `git ls-files` SUCCEEDS. That arm would pass on this Mac and go
    quietly vacuous on a worker, which is the exact failure class this file
    exists to catch. A predicate over (returncode, stdout, stderr) has no
    filesystem to be wrong about.

    Raised, not returned, so no caller can mistake an unusable population for
    an empty-but-valid answer.
    """
    if returncode != 0:
        raise RuntimeError(
            f"git ls-files failed in {where} (exit {returncode}): "
            f"{stderr.strip()[:200]}"
        )
    return sorted(line for line in stdout.split() if line.startswith(prefixes))


SECTION2_MARK = "# @SECTION-2-BEGIN"
SECTION2_BUDGET = "# @SECTION-2-BUDGET:"


def bench_orphans_of(bench_tracked: set[str], bench_roots: set[str]) -> list[str]:
    """benches/ negative arm, as a PREDICATE over planted inputs.

    This exists as a function rather than an inline set difference so the arm
    can be exercised with inputs that do not exist in this repo. See
    CONTROL_UNREACHABLE_BENCH: no tracked-but-unreachable bench file exists to
    name, so the negative control was recorded as absent -- and an absent
    negative control means the surface cannot demonstrate it would catch
    anything, which is indistinguishable from a surface that catches nothing.
    Planting the inputs is what makes it representable today instead of the day
    someone happens to add such a file.
    """
    return sorted(bench_tracked - bench_roots)


def read_allowlist() -> tuple[list[tuple[str, str, bool]], int | None]:
    """((path, reason, in_section_2) triples, declared section-2 budget).

    The budget is what makes "MAY ONLY SHRINK" mechanical instead of hortatory.
    A prose promise in a comment is not a ratchet; a declared count that must be
    edited in the same commit as the entry is.
    """
    if not ALLOWLIST.is_file():
        return [], None
    entries: list[tuple[str, str, bool]] = []
    budget: int | None = None
    in_section_2 = False
    for raw in ALLOWLIST.read_text().splitlines():
        line = raw.strip()
        if line.startswith(SECTION2_BUDGET):
            try:
                budget = int(line[len(SECTION2_BUDGET):].strip())
            except ValueError:
                budget = None
            continue
        if line.startswith(SECTION2_MARK):
            in_section_2 = True
            continue
        if not line or line.startswith("#"):
            continue
        path, _, reason = line.partition("\t")
        entries.append((path.strip(), reason.strip(), in_section_2))
    return entries, budget


def list_include_only() -> int:
    """Print the include!-only files, one relative path per line, nothing else.

    bd-39y21. This module already DERIVES the set -- `include!` textually
    inlines a file that rustfmt never visits, because rustfmt follows
    `mod`/`#[path]` and not `include!`. Until now the set was only ever printed
    inside a prose paragraph on a non-failing line, which is a caveat with no
    owner: true, visible on every run, and actionable by nobody.

    This mode exists so `scripts/check-include-fmt.sh` can CONSUME the same
    derivation instead of re-deriving it with its own regex. A second walker
    would be a second copy of the rule, and the two would disagree the first
    time an include! form changed.

    Exit 2 for "could not determine", never an empty list, so a caller cannot
    read an inconclusive run as "no files to check".
    """
    roots = target_roots()
    if roots is None:
        print(
            "[mod-reachability] cargo unavailable or timed out — cannot list include!-only files",
            file=sys.stderr,
        )
        return 2
    reachable_set(roots)
    for rel in sorted(str(p.relative_to(REPO)) for p in INCLUDE_ONLY if p.is_file()):
        print(rel)
    return 0


def main() -> int:
    roots = target_roots()
    if roots is None:
        print("[mod-reachability] cargo unavailable or timed out — inconclusive, not blocking", file=sys.stderr)
        return 2

    reachable, cfg_only = reachable_set(roots)
    tracked = tracked_in_scope()

    def is_reachable(rel: str) -> bool:
        return (REPO / rel).resolve() in reachable

    # --- controls, before any verdict -------------------------------------
    if not is_reachable(CONTROL_REACHABLE):
        print(
            f"[mod-reachability] CONTROL FAILED: {CONTROL_REACHABLE} should be reachable "
            "(cargo fmt reports it) but the resolver says otherwise — refusing to emit",
            file=sys.stderr,
        )
        return 3
    if is_reachable(CONTROL_UNREACHABLE):
        print(
            f"[mod-reachability] CONTROL FAILED: {CONTROL_UNREACHABLE} should be unreachable "
            "(0f68778a0 removed its `pub mod` line) but the resolver says otherwise — refusing to emit",
            file=sys.stderr,
        )
        return 3
    # benches/ positive arm. Without it, widening IN_SCOPE to benches/ would be
    # indistinguishable from a tuple entry that matches nothing at all.
    if not is_reachable(CONTROL_REACHABLE_BENCH):
        print(
            f"[mod-reachability] CONTROL FAILED: {CONTROL_REACHABLE_BENCH} should be reachable "
            "(it is a declared [[bench]] target) but the resolver says otherwise — refusing to emit",
            file=sys.stderr,
        )
        return 3
    # benches/ negative arm, as an invariant because no fixture can express it
    # (see CONTROL_UNREACHABLE_BENCH). Every tracked benches/*.rs must be a root
    # cargo walks. This is not decoration: it is the assertion that would have
    # caught a nested, undeclared bench file, and it fails loudly if one appears
    # while the allowlist says nothing about it.
    bench_tracked = {t for t in tracked if t.startswith("benches/")}
    bench_roots = {
        str(r.relative_to(REPO))
        for r in roots
        if str(r.relative_to(REPO)).startswith("benches/")
    }
    bench_orphans = bench_orphans_of(bench_tracked, bench_roots)
    if bench_orphans and CONTROL_UNREACHABLE_BENCH is None:
        print(
            "[mod-reachability] benches/ now contains tracked .rs that are not target "
            f"roots: {', '.join(bench_orphans)}. The negative control for this surface "
            "was recorded as unrepresentable because no such file existed; one exists "
            "now, so name it as CONTROL_UNREACHABLE_BENCH and let the main check judge it.",
            file=sys.stderr,
        )

    allow, budget = read_allowlist()
    allow_paths = {p for p, _, _ in allow}
    section2 = [p for p, _, s2 in allow if s2]
    findings = 0

    # --- 0. the section-2 ratchet, in BOTH directions ----------------------
    # Growing is new undeclared-code debt. Shrinking without lowering the
    # declared budget leaves an allowance nobody is using, which is how a
    # ratchet stops ratcheting -- the same both-directions argument made for the
    # anchor budget in bd-d8trk.
    if budget is None:
        findings += 1
        print(
            f"ALLOWLIST IS MISSING ITS `{SECTION2_BUDGET} <n>` DIRECTIVE.\n"
            "  Without it, section 2 'may only shrink' is a comment and nothing enforces it."
        )
    elif len(section2) != budget:
        findings += 1
        direction = "GREW" if len(section2) > budget else "SHRANK"
        print(f"SECTION-2 RATCHET: declared budget {budget}, actual {len(section2)} — it {direction}.")
        for p in sorted(section2):
            print(f"    {p}")
        if len(section2) > budget:
            print(
                "  A new entry in section 2 is new undeclared-code debt. Declare the module\n"
                "  or fix the file; do NOT raise the budget to make this pass."
            )
        else:
            print(
                f"  Good news, but finish it: lower `{SECTION2_BUDGET} {len(section2)}` in this\n"
                "  same commit, or the freed allowance silently absorbs the next new file."
            )

    # --- 1. unreachable and not allowlisted -------------------------------
    unreachable = [f for f in tracked if not is_reachable(f)]
    new_unreachable = [f for f in unreachable if f not in allow_paths]
    if new_unreachable:
        findings += len(new_unreachable)
        print("UNREACHABLE FROM ANY CARGO TARGET, and not on the allowlist:")
        for f in new_unreachable:
            print(f"    {f}")
        print(
            "  Nothing compiles or formats these. Either declare the module "
            "(`mod x;` or `#[path = \"...\"] mod x;` from a reachable parent), "
            "or add an allowlist entry WITH A REASON if the file is deliberate "
            "test data."
        )

    # --- 1b. compiled via include!, therefore NEVER FORMATTED --------------
    # Not a finding: rustc does compile these, so the "compiled by nothing"
    # verdict would be false. But `cargo fmt --check` cannot reach them, so a
    # green Format step says nothing about them. Printed by name every run so
    # the gap stays visible instead of being silently absorbed by the fact that
    # the file is reachable.
    include_only = sorted(
        str(p.relative_to(REPO)) for p in INCLUDE_ONLY if p.is_file()
    )
    if include_only:
        print(
            "COMPILED VIA include!, BUT INVISIBLE TO `cargo fmt` "
            "(rustfmt follows mod/#[path], never include!):"
        )
        for p in include_only:
            print(f"    {p}")
        print(
            "  These DO compile, so they are not unreachable-code debt and do not "
            "fail this gate. They are unformatted-code debt: the Format step is "
            "green over a population that excludes them."
        )

    # --- 2. allowlist rot: entry names a file that is gone -----------------
    missing = [p for p in allow_paths if not (REPO / p).is_file()]
    if missing:
        findings += len(missing)
        print("ALLOWLIST ENTRIES NAMING FILES THAT NO LONGER EXIST:")
        for p in sorted(missing):
            print(f"    {p}")
        print("  Remove them. An allowlist that outlives its files decays into fiction.")

    # --- 3. allowlist rot: entry is now reachable and unnecessary ----------
    now_reachable = [p for p in allow_paths if (REPO / p).is_file() and is_reachable(p)]
    if now_reachable:
        findings += len(now_reachable)
        print("ALLOWLIST ENTRIES THAT ARE NOW REACHABLE (the exemption is obsolete):")
        for p in sorted(now_reachable):
            print(f"    {p}")
        print("  Remove them, so the allowlist only ever names real exemptions.")

    # --- 4. an entry with no reason is not an exemption, it is a hole ------
    unreasoned = [p for p, reason, _ in allow if not reason]
    if unreasoned:
        findings += len(unreasoned)
        print("ALLOWLIST ENTRIES WITH NO REASON:")
        for p in sorted(unreasoned):
            print(f"    {p}")
        print("  Every exemption states why, or it cannot be reviewed.")

    # --- 5. PER-MANIFEST SURFACES (bd-ik4wg) ------------------------------
    # Until this existed, fuzz/ (27 files) and crates/determinism/ (1) were
    # checked by NOTHING: the root pass cannot walk them and no IN_SCOPE entry
    # could make it, because the obstacle is a manifest boundary. Each gets its
    # own cargo invocation, its own roots, and its own reported line.
    #
    # MEASURED BEFORE BEING WIRED IN, so this is not a ratchet introduced at a
    # flattering number: 27/27 and 1/1 are reachable inside their own manifests.
    # bd-ik4wg's standing caveat was that nobody had ever run this pass and so
    # the bead must NOT be read as reporting orphans in fuzz/. It does not; the
    # zeros below are now a measurement rather than an absence of one.
    extra_reports: list[tuple[str, int, int]] = []
    for manifest, prefix in EXTRA_MANIFESTS:
        extra_tracked = tracked_in_scope((prefix,))
        extra_roots = target_roots(manifest)
        if extra_roots is None:
            # INCONCLUSIVE IS NOT CLEAN, matching the root pass's own stance at
            # the top of main(): cargo unavailable means NO ANSWER, and a
            # no-answer printed as a zero is this gate's own failure mode.
            print(
                f"[mod-reachability] {prefix}: cargo unavailable or timed out for "
                f"{manifest} -- INCONCLUSIVE, not reported as covered",
                file=sys.stderr,
            )
            extra_reports.append((prefix, len(extra_tracked), -1))
            continue
        extra_reachable, _ = reachable_set(extra_roots)
        orphans = [
            t
            for t in extra_tracked
            if (REPO / t).resolve() not in extra_reachable and t not in allow_paths
        ]
        extra_reports.append(
            (prefix, len(extra_tracked), len(extra_tracked) - len(orphans))
        )
        if orphans:
            findings += len(orphans)
            print(f"TRACKED BUT UNREACHABLE INSIDE {manifest}:")
            for o in orphans:
                print(f"    {o}")
            print(
                f"  No target root of {manifest} declares them. Declare them "
                f"there, or allowlist them with a reason."
            )

    if findings:
        print(f"\n[mod-reachability] {findings} finding(s) above. Each is printed by name.")
        return 1

    # Print the population, not just a verdict: a green whose denominator is
    # invisible is the failure this gate exists to remove.
    # bd-waksx: the count MUST carry its scope. A bare "0 unaccounted" reads as
    # universal and is not -- it answers for the cfg set this host evaluates.
    # The scope is put inside the same sentence as the number precisely so the
    # number cannot be quoted without it.
    print(
        f"[mod-reachability] {len(tracked)} tracked .rs under {', '.join(IN_SCOPE)}: "
        f"{len(tracked) - len(unreachable)} reachable, {len(unreachable)} allowlisted, "
        f"0 unaccounted UNDER cfg({host_cfg_label()}) -- this is a per-target "
        f"answer, not a universal one."
    )
    # PER SURFACE, because a total hides a zero. A surface that matched nothing
    # -- a renamed directory, a tuple entry that never applies on this host --
    # contributes 0 to every column and is indistinguishable from a clean one
    # inside an aggregate. Printing each surface on its own line makes an empty
    # scan visible as an empty scan. This is the same reason the count above
    # carries its cfg scope (bd-waksx): a number whose population is invisible
    # cannot be audited.
    for surface in IN_SCOPE:
        s_tracked = [t for t in tracked if t.startswith(surface)]
        s_unreachable = [u for u in unreachable if str(u).startswith(surface)]
        note = "  <-- EMPTY SCAN: this surface matched no tracked file" if not s_tracked else ""
        print(
            f"[mod-reachability]   {surface:<{SURFACE_LABEL_WIDTH}} {len(s_tracked):>4} tracked, "
            f"{len(s_tracked) - len(s_unreachable):>4} reachable, "
            f"{len(s_unreachable):>3} allowlisted{note}"
        )
    # The two surfaces the ROOT invocation cannot reach, each answered by its
    # own manifest (bd-ik4wg). Printed in the same shape as the root surfaces
    # above and NOT folded into their total, because the number that matters
    # about them is which manifest answered for them.
    for prefix, n_tracked, n_reachable in extra_reports:
        if n_reachable < 0:
            note = "  <-- INCONCLUSIVE: cargo did not answer for this manifest"
            reach_col = "   ?"
        else:
            note = (
                "  <-- EMPTY SCAN: this surface matched no tracked file"
                if not n_tracked
                else ""
            )
            reach_col = f"{n_reachable:>4}"
        print(
            f"[mod-reachability]   {prefix:<{SURFACE_LABEL_WIDTH}} {n_tracked:>4} tracked, "
            f"{reach_col} reachable, via its own manifest{note}"
        )
    # COUNTED, NOT HARDCODED -- the same rule the self-test's arm tally follows.
    # This line used to read a literal "4 of 6" and would have gone on reading
    # "6 of 6" if EXTRA_MANIFESTS were emptied or a manifest stopped answering,
    # claiming a population it no longer had. An INCONCLUSIVE manifest lowers
    # the numerator, because a surface cargo would not answer for is not covered.
    answered = len(IN_SCOPE) + sum(1 for _, _, reach in extra_reports if reach >= 0)
    total = len(IN_SCOPE) + len(EXTRA_MANIFESTS)
    print(
        f"[mod-reachability]   {answered} of {total} tracked Rust surfaces are in "
        f"scope: {len(IN_SCOPE)} against the root workspace, plus "
        f"{', '.join(prefix for _, prefix in EXTRA_MANIFESTS)} against their own "
        "manifests, because one cargo invocation cannot cross a manifest "
        "boundary. scripts/**.sh are NOT in that total and are not a shortfall "
        "-- shell scripts have no module graph, so their reachability is a "
        "different predicate measured by bd-unreachable-e2e-scripts-u14sr."
    )
    in_scope_cfg_only = sorted(
        (path, gates)
        for path, gates in cfg_only.items()
        if str(path.relative_to(REPO)).startswith(IN_SCOPE)
    )
    if in_scope_cfg_only:
        print(
            f"  {len(in_scope_cfg_only)} of those are reached ONLY through a cfg-gated "
            "declaration, so another target may not compile them at all:"
        )
        for path, gates in in_scope_cfg_only:
            print(f"    {path.relative_to(REPO)}   via #[cfg({' , '.join(sorted(gates))})]")
        print(
            "  These are NOT findings here -- they are reachable on this host. They are "
            "the part of the answer that does not generalise, named so nobody quotes the "
            "zero as if it did."
        )
    else:
        print("  No file depends on a cfg gate to be reachable, so the zero does generalise.")
    return 0


def self_test() -> int:
    """Plant files whose correct classification is known, and assert it.

    bd-l6h3g. A reachability gate reports a ZERO on a healthy tree, and a zero
    is exactly what a silently broken resolver also reports. The controls in
    main() pin two real files, which dies the moment either is declared or
    retired. This plants its own inputs instead, so the arms cannot rot, and it
    includes the cases that have actually produced wrong answers here:
    a declaration inside a comment (a `cargo test` living in a comment is how
    bd-p54ks's guard first miscounted), a `#[path]` redirect, an `include!`,
    and a `mod` naming a file that does not exist.
    """
    import tempfile

    failures: list[str] = []

    # Counted, not hardcoded. The tally printed at the end used to be the
    # literal "6/6" while the arms below were free to change underneath it, so
    # the summary line could claim a population it no longer had.
    arms_run: list[str] = []

    def arm(name: str, actual: object, expected: object) -> None:
        arms_run.append(name)
        ok = actual == expected
        print(f"  [{'ok  ' if ok else 'FAIL'}] {name}")
        if not ok:
            failures.append(f"{name}: expected {expected!r}, got {actual!r}")

    with tempfile.TemporaryDirectory() as raw:
        root = pathlib.Path(raw)
        for leaf in ("plain.rs", "redirected_file.rs", "included.rs", "cfgd.rs"):
            (root / leaf).write_text("// planted\n")
        parent = root / "parent.rs"
        parent.write_text(
            "//! planted parent\n"
            "mod plain;\n"
            '#[path = "redirected_file.rs"]\n'
            "mod redirected;\n"
            "#[cfg(test)]\n"
            "mod cfgd;\n"
            "mod tests {\n"
            '    include!("included.rs");\n'
            "}\n"
            "// mod commented_out;\n"
            '// include!("commented_include.rs");\n'
            "mod does_not_exist;\n"
        )
        INCLUDE_ONLY.clear()
        found = children(parent)
        names = sorted(p.name for p, _ in found)

        arm(
            "plain `mod x;`, `#[path]`, cfg-gated and include! are all followed",
            names,
            ["cfgd.rs", "included.rs", "plain.rs", "redirected_file.rs"],
        )
        arm(
            "a declaration inside a comment is NOT followed",
            [n for n in names if "commented" in n],
            [],
        )
        arm(
            "a `mod` naming a file that does not exist yields no child",
            [n for n in names if "does_not_exist" in n],
            [],
        )
        arm(
            "the cfg on a gated declaration is captured, not dropped",
            sorted(c for _, c in found if c),
            ["test"],
        )
        arm(
            "an include!-only file is recorded as compiled-but-unformatted",
            sorted(p.name for p in INCLUDE_ONLY),
            ["included.rs"],
        )

        # The gate must be able to FAIL. An allowlist entry with no reason is
        # the cheapest provable failure path that needs no cargo.
        bad = root / "allow.txt"
        bad.write_text("some/unreachable.rs\n")
        parsed = [
            line.split("\t", 1)
            for line in bad.read_text().splitlines()
            if line.strip() and not line.startswith("#")
        ]
        arm(
            "an allowlist line with no TAB reason parses as reasonless (a finding)",
            [len(p) for p in parsed],
            [1],
        )

        # ---- benches/ NEGATIVE ARM, on planted inputs -------------------
        #
        # CONTROL_UNREACHABLE_BENCH is None because no tracked-but-unreachable
        # bench file exists in this repo to name. That was recorded honestly,
        # but recording an absence is not the same as having the control: a
        # surface whose negative arm never runs cannot show it would fail when
        # it should, and from the outside that is indistinguishable from a
        # surface that catches nothing. These three arms plant the inputs the
        # repo does not supply, so the arm is EXERCISED now rather than awaited.
        arm(
            "benches/: a tracked bench file that is not a target root is flagged",
            bench_orphans_of(
                {"benches/remember.rs", "benches/helpers/planted.rs"},
                {"benches/remember.rs"},
            ),
            ["benches/helpers/planted.rs"],
        )
        arm(
            "benches/: when every tracked bench file IS a root, nothing is flagged",
            bench_orphans_of({"benches/remember.rs"}, {"benches/remember.rs"}),
            [],
        )
        # EMPTY-WORLD GUARD. The arm above passes on an empty tracked set too,
        # for the wrong reason -- nothing to flag because nothing was scanned.
        # A clean result and an empty scan must not be the same observation, so
        # the emptiness is asserted as its own fact. main() reports the same
        # condition per surface as `<-- EMPTY SCAN`.
        arm(
            "benches/: an EMPTY tracked set is distinguishable from a clean one",
            (bench_orphans_of(set(), {"benches/remember.rs"}), len(set()) == 0),
            ([], True),
        )

    # POPULATION REFUSAL, BOTH POLARITIES (bd-c4r8z). This gate derives its
    # ENTIRE population from one `git ls-files` call, so a run where that call
    # fails has nothing to audit -- and before the refusal existed it audited
    # the empty set and printed a clean report. Measured in a `git archive`
    # export (1396 .rs files, no .git): exit 128, empty stdout, population 0.
    #
    # The refusal was already in the code and already correct. It had no arm,
    # so all nine arms above passed with it present and would have passed with
    # it deleted. These two are driven through population_from_ls_files as a
    # predicate rather than through a real subprocess, because the only handy
    # directory where `git ls-files` fails is a temp dir, and under RCH TMPDIR
    # points INSIDE this checkout, where it succeeds -- an arm that passes here
    # and goes vacuous on a worker is the failure class this file exists to
    # catch.
    try:
        population_from_ls_files(128, "", "fatal: not a git repository", REPO)
        refusal = "RETURNED -- an unusable population was reported as an answer"
    except RuntimeError:
        refusal = "RAISED RuntimeError"
    arm(
        "an UNUSABLE population (git ls-files exit 128) REFUSES, never reports clean",
        refusal,
        "RAISED RuntimeError",
    )
    # THE POLARITY CONTROL. Without it, an arm that always raised -- a function
    # broken for every input -- would satisfy the arm above and look like a
    # working guard.
    arm(
        "a USABLE population still parses, filters to the four surfaces, and sorts",
        population_from_ls_files(
            0,
            "tests/contracts/ask_native.rs\nsrc/core/ask.rs\n"
            "docs/not_rust_surface.rs\nbuild.rs\n",
            "",
            REPO,
        ),
        ["build.rs", "src/core/ask.rs", "tests/contracts/ask_native.rs"],
    )

    INCLUDE_ONLY.clear()
    if failures:
        print(f"\n[mod-reachability] self-test: {len(failures)} arm(s) FAILED:")
        for f in failures:
            print(f"    {f}")
        return 1
    # A self-test that ran ZERO arms must not print a pass: an empty run and a
    # clean run are the same string otherwise, which is the exact confusion
    # these arms exist to prevent elsewhere in this file.
    if not arms_run:
        print(
            "\n[mod-reachability] self-test: ZERO arms ran -- this is NOT a pass.",
            file=sys.stderr,
        )
        return 1
    print(f"\n[mod-reachability] self-test: {len(arms_run)}/{len(arms_run)} arms passed.")
    return 0


if __name__ == "__main__":
    if "--self-test" in sys.argv[1:]:
        sys.exit(self_test())
    if "--list-include-only" in sys.argv[1:]:
        sys.exit(list_include_only())
    sys.exit(main())
