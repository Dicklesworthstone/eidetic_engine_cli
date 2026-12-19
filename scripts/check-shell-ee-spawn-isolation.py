#!/usr/bin/env python3
"""Shrink-only ratchet for shell E2E `ee` data-dir isolation (bd-xuznt).

Shell E2E, Doctor verification and fixture scripts, benchmarks and release probes
that invoke `ee` must isolate `HOME` and the `XDG_*` data/config/cache/state
directories (plus `EE_EMBED_DOWNLOAD=off` by default) so running a shell E2E
never reads or mutates the operator's live `~/.local/share/ee` store, global
event log, or embedding cache.

Check the order of recognizable shell commands. A setup helper must be
loaded and called before use. Direct exports must cover all five roots.
Report indirect dispatch separately when shell text cannot establish order.

Usage:
    scripts/check-shell-ee-spawn-isolation.py              # gate
    scripts/check-shell-ee-spawn-isolation.py --json
    scripts/check-shell-ee-spawn-isolation.py --self-test  # planted arms
"""

from __future__ import annotations

import argparse
import json
import re
import shlex
import sys
from collections.abc import Iterator
from pathlib import Path

BASELINE = "tests/fixtures/ee_shell_spawn_isolation_baseline.tsv"
E2E_LIB = "scripts/e2e_lib"
DOCTOR_FIXTURES = "tests/doctor_fixtures"
SCRIPT_DIR_ASSIGNMENT = 'SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"'

SPAWN_PATTERNS = (
    re.compile(r"\$\{?EE_BIN(?:ARY|_RESOLVED|_ABS)?\b"),
    # The reality-check drivers pass the binary to a Python heredoc.
    re.compile(r"(?m)^[ \t]*(?:exec[ \t]+)?python3[ \t]+[^\n]*\$\{?EE_BIN_ARG\b"),
    re.compile(r"\bharness_(?:init|ee(?:_with_env|_expect_error|_timed)?)\b"),
    re.compile(r"\bepic_setup\b"),
    re.compile(r"\brun_capture\b"),
    re.compile(r"\brun_ee(?:_json)?\b"),
    re.compile(r"\bcapture_ee\b"),
    re.compile(r"\bee_capture\b"),
    re.compile(r"\bee_assert_(?:ok|fail|json|exit)\b"),
    re.compile(r"\binvoke_ee\b"),
    re.compile(r"\bee_resolve_(?:fixture_)?binary\b"),
    # These helpers perform their own setup and dispatch inside lib.sh.
    # Keep them in the indirect inventory even without a visible CLI call.
    re.compile(r"(?m)^\s*doctor_fixture_(?:assert|graph_source|assert_graph_guidance)\b"),
)

SETUP = {
    "lib/e2e_harness.sh": ("harness_init", "with_temp_workspace", "ee_isolate_data_dirs"),
    "e2e_lib.sh": ("harness_init", "with_temp_workspace"),
    "lib/shared.sh": ("epic_setup", "ee_isolate_data_dirs"),
    "lib/fake_tailscale.sh": ("ft_init",),
    "lib/ee_binary_resolution.sh": ("ee_isolate_data_dirs",),
    "lib/e2e_tmproot.sh": ("ee_isolate_data_dirs",),
}
ROOTS = {"HOME", "XDG_DATA_HOME", "XDG_CONFIG_HOME", "XDG_CACHE_HOME", "XDG_STATE_HOME"}
# end_temp_workspace can restore these even after a fresh child setup.
SAVED_ROOTS = {
    name: f"_HARNESS_SAVED_{name}"
    for name in ROOTS | {"XDG_RUNTIME_DIR", "EE_PROFILE", "EE_L2_PACK_CACHE_DIR"}
}
REDIRECTS = {
    "EE_DATABASE_PATH", "EE_INDEX_DIR", "EE_WORKSPACE", "EE_WORKSPACE_REGISTRY", "EE_PROFILE",
    "EE_SHARDS_DIR", "XDG_RUNTIME_DIR", "EE_FLIGHT_RECORDER_DIR",
    "EE_DEMO_EVIDENCE_ROOT", "EE_SHARD_FANOUT_ENABLED", "EE_SCIENCE_BACKEND_PATH",
    "EE_MESH_ENABLED", "EE_MESH_MODE", "EE_TAILSCALE_BINARY_OVERRIDE", "EE_TAILSCALE_PROBE_SOCKET_OVERRIDE",
    "EE_AMBIENT_CONTEXT_STATE_DIR", "EE_L2_PACK_CACHE_DIR", "EE_REFLECTION_HMAC_KEY_PATH",
    "CASS_DATA_DIR", "CASS_DB_PATH", "EE_CASS_BINARY", "CODEX_HOME", "CLAUDE_CONFIG_DIR",
}
SOURCE = re.compile(
    r"""^(?:source|\.)\s+(.+?\.sh)["']?(?:\s+\|\|\s+exit\s+\d+)?(?:\s+#.*)?$"""
)
FUNCTION = re.compile(r"^(?:function\s+)?(\w+)\s*\(\s*\)\s*\{")
# Consume case patterns before treating their alternatives as pipelines.
# One word can mix literals, bracket globs, quotes and escaped separators.
# A standalone "(ee)" is a subshell, not the start of an arm.
CASE_PATTERN = r"""(?!#)(?:[^\s'"\\;&|()<>$]|\$(?!\{)|\$\{[^}]*\}|'[^']*'|"(?:[^"\\]|\\.)*"|\\.)+"""
CASE_ARM = rf"""\s*{CASE_PATTERN}(?:\s*\|\s*{CASE_PATTERN})*\s*\)\s*"""
CASE_LABEL = rf"""(?!\({CASE_ARM}(?:[;&|#]|[0-9]*[<>]|$))\(?{CASE_ARM}"""
CASE_HEADER = rf"""case\s+{CASE_PATTERN}\s+in"""
# Skip quoted words, tests and descriptor redirections
# before recognizing a command boundary. "prep 2>&1 &" still runs in a child.
CALL_TOKEN = re.compile(
    rf"""(?:^|(?<=;)|(?<=;&))\s*(?:(?P<header>{CASE_HEADER})\s+)?(?P<label>{CASE_LABEL})|"""
    r"""'[^']*'|"(?:[^"\\]|\\.)*"|\\.|(?<!\S)\#.*|\[\[.*?\]\]|\(\(.*?\)\)|"""
    r"""[<>]&|&>>?|>\||(?P<operator>&&|\|\||;;&|;&|;;|[;&|]|$)"""
)
# One assignment can contain quoted spaces, escaped separators or an empty
# value. Read the whole word so NOTE="example HOME=here" never sets HOME.
ASSIGNMENT = re.compile(r"""([A-Za-z_]\w*)(\+?)=((?:[^\s'"\\;&|]|\\.|'[^']*'|"(?:[^"\\]|\\.)*")*)""")
# Match complete words here. Only env interprets them as options or
# assignments, after shell quote removal (even in the middle of a name).
SHELL_WORD = re.compile(
    r"""(?!#)(?:[^\s'"`\\;&|()<>]|\\.|'[^']*'|"(?:[^"\\]|\\.)*")+(?=[\s`;&|)<>]|$)\s*"""
)
# Redirections are removed by the shell before env sees argv. A descriptor
# must be a separate token adjacent to the operator (ee2>log runs ee2).
# Consume quoted and escaped characters first so literal operators survive.
REDIRECTION = re.compile(
    r"""'[^']*'|"(?:[^"\\]|\\.)*"|\\.|"""
    rf"""(?P<redirect>(?:(?<!\S)[0-9]+)?(?:&>>?|>[>&|]?|<<<|<<-?|<[>&]?)\s*{SHELL_WORD.pattern})"""
)
ENV_OPTION = re.compile(r"-(i*)([uCS])(.*)|--(unset|chdir|split-string)(?:=(.*))?")
# In env -S a bare \_ separates arguments. Leave quoted text and escaped
# backslashes intact so they cannot introduce another option or command.
ENV_SPLIT_TOKEN = re.compile(r"""'[^']*'|"(?:[^"\\]|\\.)*"|\\.""")
ENV_EXPANSION = re.compile(r"""\\.|'[^']*'|"(?:[^"\\]|\\.)*"|\$|\{(?=[^,}]*,[^}]*\})""")
STANDALONE = re.compile(
    rf"(?P<export>export\s+)?(?P<assignments>{ASSIGNMENT.pattern}(?:\s+{ASSIGNMENT.pattern})*)(?:\s+#.*)?"
)
EE_COMMAND = re.compile(
    r"""\$\{?(?:REAL_EE|LIVE_EE_BIN|EE_BIN(?:ARY|_RESOLVED|_ABS)?)\}?|ee|"""
    r"""\$(?:ee_bin|\{ee_bin\}|EE_DOCTOR_FIXTURE_BINARY|\{EE_DOCTOR_FIXTURE_BINARY(?::-ee)?\})|"""
    r"""doctor_fixture_(?:healthy_store|seed_image|under_condition|assert_(?:pinned_gap|report_only|guidance_only))|"""
    r"""harness_ee(?:_with_env|_expect_error|_timed)?|run_ee(?:_json)?(?:_env)?|"""
    r"""ee_json|ee_global|ee_(?:in_)?workspace|"""
    r"""run_capture|capture_ee|ee_capture|invoke_ee|ee_assert_(?:ok|fail|json|exit)"""
)
COMMAND_PREFIX = re.compile(
    r"""\s*(?:\(\s*)?(?:(?:if|elif|then|else|while|until|do)\s+)*"""
    rf"""(?:!\s+)?(?:time\s+)?(?P<assignments>(?:{ASSIGNMENT.pattern}\s+)*)"""
    r"""(?:(?:exec|command|e2e_log_command)\s+(?:--\s+)?)?"""
)


def shell_lines(text: str) -> Iterator[str]:
    """Keep continued assignments and options with the command they modify."""
    pending = ""
    heredoc = ""
    for raw in text.splitlines():
        if heredoc:
            if raw.strip() == heredoc:
                heredoc = ""
            continue
        line = pending + raw
        pending = ""
        if line.endswith("\\"):
            # A quoted backslash pair or a comment cannot escape a newline.
            tokens = re.finditer(r"""'[^']*(?:'|$)|"(?:[^"\\]|\\.)*"|\\.|(?<!\S)#.*|\\$""", line)
            if any(token[0] == "\\" for token in tokens):
                pending = line[:-1]
                continue
        line = line.strip()
        if not line or line.startswith("#"):
            continue
        if marker := re.search(r"""(?<!<)<<-?\s*['"]?(\w+)['"]?\s*$""", line):
            heredoc = marker[1]
        yield line


def env_assignment_may_split(word: str) -> bool:
    # Unlike NOTE=$text env, env NOTE=$text passes ordinary shell arguments.
    # Extra fields can introduce a second assignment such as EE_DATABASE_PATH.
    # Brace lists can expand the assignment name itself. Quoted positional
    # and array lists can also produce multiple arguments.
    for part in ENV_EXPANSION.finditer(word):
        if part[0] in ("$", "{"):
            return True
        if part[0].startswith('"'):
            quoted = re.sub(r"\\.", "", part[0])
            if re.search(r"\$(?:@|\{(?:@|[^}]*\[@\]))", quoted):
                return True
    return False


def without_redirections(line: str) -> str:
    return REDIRECTION.sub(lambda m: " " if m["redirect"] else m[0], line)


# A NUL cannot occur in a shell argument. The dollar preserves the field
# splitting check, and the marker prevents trusting a computed HOME as a path.
SUBSTITUTION = "$\0"
SUBSHELL_PREFIX = re.compile(r"(?:^|[;&|])\s*(?:(?:if|elif|then|else|while|until|do|!|time)\s+)*$")
PAREN_CASE_LABEL = re.compile(CASE_LABEL)
# A case arm without an opening parenthesis still ends in ')'. Inside
# a child shell this closes the pattern, not the child.
CHILD_CASE_ARM = re.compile(
    rf"""(?:(?<=[(`;&|\n])\s*{CASE_HEADER}\s+|;;|;&)(?!\s*esac\b){CASE_ARM}\Z"""
)


def split_substitutions(line: str) -> tuple[str, list[str]]:
    """Mask child shells without moving the parent's command boundaries."""
    if "(" not in line and "`" not in line:
        return line, []
    children = []
    outer = []
    offset = begin = body = 0
    quote = ""
    parents: list[tuple[str, str]] = []
    escaped = -1
    comment_end = 0

    def capture(end: int, stop: int) -> None:
        # In $((ee)) the name is arithmetic, not an executable. Keep the
        # arithmetic delimiters so real substitutions inside still run.
        if line.startswith("$((", begin):
            children.append(line[begin + 1:stop])
        else:
            children.append(line[body:end])
        width = stop - begin
        outer.append(SUBSTITUTION.ljust(width, "x")[:width])

    for token in re.finditer(r"""[\\'"`]|[$<>]\(|[()#]""", line):
        char = token[0]
        if token.start() == escaped or token.start() < comment_end:
            continue
        if quote == "'":
            if char == "'":
                quote = ""
        elif char == "\\":
            escaped = token.end()
        elif parents and parents[-1][0] == char and (char == "`" or not quote):
            if char == ")" and CHILD_CASE_ARM.search(line, body, token.end()):
                continue
            _, quote = parents.pop()
            if not parents:
                capture(token.start(), token.end())
                offset = token.end()
        elif char in ("$(", "`") or (not quote and char in ("<(", ">(")):
            if not parents:
                begin, body = token.span()
                outer.append(line[offset:begin])
            parents.append(("`" if char == "`" else ")", quote))
            quote = ""
        elif quote:
            if char == quote:
                quote = ""
        elif char in ("'", '"'):
            quote = char
        elif char == "#" and (not token.start() or line[token.start() - 1] in " \t(;&|"):
            comment_end = line.find("\n", token.end())
            if comment_end == -1:
                break
        elif char == "(" and parents:
            parents.append((")", quote))
        elif char == "(" and not line.startswith("((", token.start()):
            # Only command position opens a subshell. Leave array assignments,
            # arithmetic, function declarations and case labels to their parsers.
            start = line.rfind("\n", 0, token.start()) + 1
            end = line.find("\n", token.end())
            if SUBSHELL_PREFIX.search(line[start:token.start()]) and not PAREN_CASE_LABEL.match(
                line, token.start(), len(line) if end == -1 else end
            ):
                begin, body = token.span()
                outer.append(line[offset:begin])
                parents.append((")", ""))
    if parents and "\n" not in line[begin:]:
        # Keep the visible command prefix of a multiline capture. Later
        # lines will still be inspected independently by shell_lines.
        capture(len(line), len(line))
    else:
        outer.append(line[offset:])
    return "".join(outer), children


def launches(
    line: str, *, fixture: bool = False,
) -> Iterator[tuple[set[str], set[str], set[str], bool, bool]]:
    """Yield shell and env assignments, unsets, clear flag and unknown env changes."""
    pending = list(reversed(command_parts(line)))
    while pending:
        part, scope = pending.pop()
        if scope == "background":
            pending.extend(reversed(command_parts(part)))
            continue
        outer, children = split_substitutions(part)
        for child in reversed(children):
            for nested in reversed(list(group_captures(child.splitlines()))):
                pending.extend(reversed(command_parts(nested)))
        command = without_redirections(outer)
        spawn = COMMAND_PREFIX.match(command)
        if not spawn:
            continue
        assigned = {name for name, _, _ in ASSIGNMENT.findall(spawn["assignments"])}
        restored: set[str] = set()
        removed: set[str] = set()
        clear = False
        dynamic = False
        options = True
        via_env = False
        unknown_executable = False
        args = command[spawn.end():]
        pos = 0
        # Consume an option's operand before looking for the executable.
        # In "env -u ee -u HOME ee", only the second ee is a command.
        while word := SHELL_WORD.match(args, pos):
            pos = word.end()
            arg = shlex.split(word[0])[0]
            if arg in ("env", "/usr/bin/env", "/bin/env"):
                # Nested env parses options again, even after an outer --.
                via_env = options = True
                continue
            # Match the complete executable after shell quote removal. Only
            # env treats a quoted NOTE=/bin/ee argument as an assignment.
            assignment = "=" in arg if via_env else bool(ASSIGNMENT.fullmatch(word[0].rstrip()))
            # condition.sh runs the harness-supplied command. Its executable
            # and any additional environment overrides are unknown here.
            # Do not mistake forwarded arguments to another executable
            # (env -i ... "$br_bin" "$@") for a command in their own right.
            if fixture and not unknown_executable and arg in ("$@", "${@}"):
                yield assigned, restored, removed, clear, True
                break
            if not assignment and not arg.startswith("-") and (
                arg.endswith("/ee") or EE_COMMAND.fullmatch(arg)
            ):
                dynamic |= arg == "doctor_fixture_under_condition"
                yield assigned, restored, removed, clear, dynamic
                break
            if not via_env:
                break
            if options and arg == "--":
                options = False
            elif options and (arg in ("--ignore-environment", "-") or re.fullmatch("-i+", arg)):
                clear = True
                restored.clear()
            elif options and (option := ENV_OPTION.fullmatch(arg)):
                flags, short, attached, long_name, value = option.groups()
                if flags:
                    clear = True
                    restored.clear()
                if short:
                    value = attached or None
                if value is None:
                    operand = SHELL_WORD.match(args, pos)
                    if not operand:
                        break
                    pos = operand.end()
                    value = shlex.split(operand[0])[0]
                if short == "S" or long_name == "split-string":
                    # env reinserts these words before the rest of argv.
                    # Follow visible options and the command, but do not
                    # certify env's own expansion language as shell syntax.
                    dynamic = True
                    value = ENV_SPLIT_TOKEN.sub(lambda m: " " if m[0] == r"\_" else m[0], value)
                    args = f"{value} {args[pos:]}".lstrip()
                    pos = 0
                elif short == "C" or long_name == "chdir":
                    # Changing directory can redirect workspace discovery.
                    dynamic = True
                else:
                    dynamic |= "$" in value
                    removed.add(value)
                    restored.discard(value)
            elif assignment and not arg.startswith("-"):
                options = False
                name, _, value = arg.partition("=")
                dynamic |= "$" in name or env_assignment_may_split(word[0])
                if name in ROOTS and not value:
                    removed.add(name)
                    restored.discard(name)
                else:
                    restored.add(name)
            elif "$" in arg:
                dynamic = True
                unknown_executable = True
            else:
                # "env echo ee" runs echo, not ee.
                break


def spawns_ee(text: str, *, fixture: bool = False) -> bool:
    code = "\n".join(line for line in text.splitlines() if not line.lstrip().startswith("#"))
    return any(pattern.search(code) for pattern in SPAWN_PATTERNS) or any(
        any(launches(line, fixture=fixture))
        for line in group_captures([FUNCTION.sub("", s).lstrip() for s in shell_lines(text)])
    )


def command_parts(line: str) -> list[tuple[str, str]]:
    """Keep shell order and scope for simple lists. Case patterns can contain pipes."""
    parts = []
    group = []
    group_start = 0
    start = 0
    previous = ""
    outer, _ = split_substitutions(line)
    for match in CALL_TOKEN.finditer(outer):
        if match["label"]:
            if match["header"]:
                parts.append((line[match.start("header"):match.end("header")], "parent"))
            start = group_start = match.end()
            continue
        operator = match["operator"]
        if operator is None:
            continue
        scope = "parent"
        if previous == "|" or operator == "|":
            scope = "child"
        elif previous in ("&&", "||"):
            scope = "conditional"
        group.append((line[start:match.start()].strip(), scope))
        if operator in (";", ";;", ";&", ";;&", "&", ""):
            # A background list shares one shell. In "unset HOME && work &"
            # the unset reaches work, but never reaches the parent.
            if operator == "&":
                parts.append((line[group_start:match.start()].strip(), "background"))
            else:
                parts.extend(group)
                if operator in (";;", ";&", ";;&"):
                    parts.append((operator, "parent"))
            group = []
            group_start = match.end()
        start = match.end()
        previous = operator
    return parts


def script_body(text: str) -> tuple[list[str], dict[str, list[str]]]:
    functions: dict[str, list[str]] = {}
    commands: list[str] = []
    body = commands
    for line in shell_lines(text):
        if header := FUNCTION.match(line):
            body = functions[header[1]] = []
            line = line[header.end() :].strip()
            if re.search(r"(?:^|[;\s])\}$", line):
                body.append(line[:-1].rstrip(" ;"))
                body = commands
            elif line:
                body.append(line)
            continue
        if line == "}":
            body = commands
            continue
        body.append(line)
    return commands, functions


def fixture_setup_helpers(library: str) -> frozenset[str]:
    """Verify the setup chain in lib.sh before trusting it at a call site."""
    # The shared imports precede the first definition. Probe each function
    # with a subsequent launch in the caller, so a helper that only prints
    # a path, or isolates a subshell, cannot establish isolation.
    preamble = []
    for line in shell_lines(library):
        if FUNCTION.match(line):
            break
        preamble.append(line)
    _, functions = script_body(library)
    verified = set()
    for name in ("doctor_fixture_prepare_target", "doctor_fixture_isolate"):
        if name not in functions:
            continue
        commands = [*preamble, f'{name} "$target"', 'ee doctor']
        overrides: set[str] = set()
        status = check_commands(commands, functions, set(), REDIRECTS.copy(), (), overrides)
        if status == "isolated" and not overrides:
            verified.add(name)
    return frozenset(verified)


def isolation_status(
    text: str, *, script_dir: Path | None = None, fixture_helpers: frozenset[str] = frozenset(),
) -> str:
    """Follow straight-line setup, including the common main -> setup idiom."""
    commands, functions = script_body(text)
    overrides: set[str] = set()
    # The five roots need explicit setup. Optional redirects start with no
    # observed assignment, but an export can supersede even a valid setup.
    # Before the first workspace there is no saved redirect to restore.
    trusted = REDIRECTS.union(SAVED_ROOTS.values())
    loaded = {E2E_LIB} if script_dir == Path(E2E_LIB) else set()
    if script_dir and script_dir.parent == Path(DOCTOR_FIXTURES) and script_dir.name.startswith("fm-"):
        loaded.add(DOCTOR_FIXTURES)
    status = check_commands(commands, functions, loaded, trusted, (), overrides, fixture_helpers)
    return "unresolved" if overrides and status == "isolated" else status


def group_captures(lines: list[str]) -> Iterator[str]:
    """Split only at newlines outside child shells, preserving the original text."""
    text = "\n".join(lines)
    outer, _ = split_substitutions(text)
    start = 0
    for boundary in re.finditer("\n", outer):
        yield text[start:boundary.start()]
        start = boundary.end()
    if start < len(text):
        yield text[start:]


def check_commands(
    commands: list[str], functions: dict[str, list[str]], loaded: set[str],
    trusted: set[str], ancestors: tuple[str, ...], overrides: set[str],
    fixture_helpers: frozenset[str] = frozenset(),
) -> str:
    branches: list[tuple[set[str], set[str]]] = []
    case_entries: list[tuple[set[str], set[str]]] = []
    dispatched = False
    # An earlier call cannot establish safety after an unset or a branch.
    # Track the current call chain only, so recursion still terminates.
    pending: list[tuple[str, tuple[str, ...], str]] = []

    def enqueue(lines: list[str], callers: tuple[str, ...]) -> None:
        for line in reversed(list(group_captures(lines))):
            pending.extend((part, callers, mode) for part, mode in reversed(command_parts(line)))

    enqueue(commands, ancestors)
    while pending:
        line, callers, scope = pending.pop()
        # A background list must be split in its own shell first. In
        # "unset HOME && echo $(ee) &" the unset precedes the expansion.
        # Expansion runs before the outer command (including a setup helper).
        # Changes within one substitution reach later commands there, never
        # a sibling substitution or the parent.
        binds_script_dir = line == SCRIPT_DIR_ASSIGNMENT
        fixture = DOCTOR_FIXTURES in loaded
        fixture_source = fixture and (
            line == '. "$(dirname "${BASH_SOURCE[0]}")/../lib.sh"'
            or ("SCRIPT_DIR" in trusted and line == '. "$SCRIPT_DIR/../lib.sh"')
        )
        line, children = ("", [line]) if scope == "background" else split_substitutions(line)
        for body in children:
            child = check_commands(
                body.splitlines(), functions, loaded.copy(), trusted.copy(), callers, overrides,
                fixture_helpers,
            )
            if child == "unisolated":
                return child
            dispatched |= child == "isolated"
        line = without_redirections(line).strip()
        if not line or line.startswith("#"):
            continue
        # In "if test_a | test_b", only the tests run in children. The
        # branch itself belongs to the shell that runs the body.
        parts = line.split(maxsplit=1)
        word = parts[0]
        if word in ("if", "case", "for", "while", "until"):
            branches.append((loaded.copy(), trusted.copy()))
            if word == "case":
                case_entries.append((loaded.copy(), trusted.copy()))
        if word in (";;", ";&", ";;&") and case_entries and branches:
            # Each arm starts from the same environment. Save its losses
            # for esac, but never let its setup authorize a sibling arm.
            branches[-1][0].intersection_update(loaded)
            branches[-1][1].intersection_update(trusted)
            # With ;;& Bash resumes pattern matching. It can skip any
            # number of arms, including their ;; terminators, so losses
            # must also reach every later direct entry in this case.
            if word == ";;&":
                case_entries[-1][0].intersection_update(loaded)
                case_entries[-1][1].intersection_update(trusted)
            # Bash fallthrough may carry a loss into the next arm, which
            # might also be entered directly without any earlier setup.
            if word == ";;":
                loaded.clear()
                loaded.update(case_entries[-1][0])
                trusted.clear()
                trusted.update(case_entries[-1][1])
            else:
                loaded.intersection_update(case_entries[-1][0])
                trusted.intersection_update(case_entries[-1][1])
            continue
        if word == "esac" and case_entries:
            case_entries.pop()
        if word in ("else", "elif", "fi", "esac", "done") and branches:
            # A skipped branch cannot contribute setup. A taken branch can
            # invalidate setup that preceded it.
            branches[-1][0].intersection_update(loaded)
            branches[-1][1].intersection_update(trusted)
            # Keep the caller's sets alive across nested branch joins.
            # Rebinding here would lose a later unset when the call returns.
            loaded.intersection_update(branches[-1][0])
            trusted.intersection_update(branches[-1][1])
            if word not in ("else", "elif"):
                branches.pop()
        # An inline condition or body can run any command, including
        # assignments and unsets. Reuse the ordinary command checks. A
        # condition may invalidate earlier setup but cannot guarantee it.
        if word in ("if", "elif", "while", "until", "then", "else", "do", "!"):
            if len(parts) == 2:
                if scope == "parent" and word in ("if", "elif", "while", "until"):
                    scope = "conditional"
                pending.append((parts[1], callers, scope))
            continue
        if scope != "parent":
            child_loaded, child_trusted = loaded.copy(), trusted.copy()
            child = check_commands([line], functions, child_loaded, child_trusted, callers, overrides,
                                   fixture_helpers)
            if child == "unisolated":
                return child
            dispatched |= child == "isolated"
            if scope == "conditional":
                loaded.intersection_update(child_loaded)
                trusted.intersection_update(child_trusted)
            continue
        if word in functions and word not in callers:
            enqueue(functions[word], (*callers, word))
            continue
        for assigned, restored, removed, clear, dynamic in launches(line, fixture=fixture):
            dispatched = True
            if dynamic:
                overrides.add("env")
            # env -i discards all prior exports. A complete replacement
            # still goes to manual review as a per-command override below.
            if not ROOTS <= (restored if clear else trusted):
                return "unisolated"
            if (removed & ROOTS) - restored:
                return "unisolated"
            # env unsets names after shell prefix assignments, then applies
            # its own assignments before the child starts.
            redirects = REDIRECTS - trusted - removed
            if "XDG_RUNTIME_DIR" in removed:
                redirects.add("XDG_RUNTIME_DIR")
            # Per-command roots may be intentional fixtures, but prior
            # exports alone cannot establish where the child reads.
            overrides.update(redirects, ((assigned - removed) | restored) & (ROOTS | REDIRECTS))
        if source := SOURCE.fullmatch(line):
            path = source[1]
            if fixture_source:
                loaded.update(fixture_helpers)
            elif fixture and path.endswith("/env.sh"):
                overrides.add("fixture_environment")
            for library, helpers in SETUP.items():
                if path.endswith("/" + library):
                    loaded.update(helpers)
            # Only the nested E2Es load the setup by its sibling name.
            # A conditional, reassigned or unset SCRIPT_DIR cannot vouch for it.
            if path.endswith("/e2e_lib/agent_ergonomics_lib.sh") or (
                E2E_LIB in loaded and "SCRIPT_DIR" in trusted
                and line == 'source "$SCRIPT_DIR/agent_ergonomics_lib.sh"'
            ):
                trusted.update(ROOTS, REDIRECTS)
            continue
        if (
            word in loaded
            and word not in functions
            and re.fullmatch(r"\w+\s+[^#;&|\s]+(?:\s+[^#;&|\s]+)*(?:\s+#.*)?", line)
        ):
            if word == "with_temp_workspace":
                # Repeated opens do not replace the original saved values.
                # Carry any possible loss through the normal branch joins.
                for name, saved in SAVED_ROOTS.items():
                    if name not in trusted:
                        trusted.discard(saved)
            trusted.update(ROOTS, REDIRECTS)
            continue
        if match := STANDALONE.fullmatch(line):
            for name, append, value in ASSIGNMENT.findall(match["assignments"]):
                trusted.discard(name)
                if name == "SCRIPT_DIR" and binds_script_dir:
                    trusted.add(name)
                if name not in ROOTS:
                    continue
                if (
                    match["export"]
                    and not append
                    and value.strip("\"'")
                    and SUBSTITUTION not in value
                    and not re.search(r"\$\{?(?:HOME|XDG_\w+_HOME)\b", value)
                ):
                    trusted.add(name)
        elif word in ("unset", "local", "declare", "typeset", "readonly", "export"):
            # Quoting a name does not protect its binding. Declarations
            # can shadow an exported root, and export -n removes it.
            try:
                args = shlex.split(line, comments=True)[1:]
            except ValueError:
                args = line.split()[1:]
            # A bare export preserves an existing value. Assignments missed
            # by STANDALONE (e.g. export "HOME=") cannot establish safety.
            flags = [arg for arg in args if arg.startswith("-")]
            unexport = any("n" in flag for flag in flags)
            unset_variable = word == "unset" and all(flag in ("-v", "--") for flag in flags)
            for arg in args:
                name = arg.partition("=")[0].removesuffix("+")
                if name in REDIRECTS and unset_variable and name != "XDG_RUNTIME_DIR":
                    trusted.add(name)
                elif word != "export" or unexport or "=" in arg or name in REDIRECTS:
                    trusted.discard(name)
        if word == "end_temp_workspace" and "with_temp_workspace" in loaded and word not in functions:
            # Teardown runs after substitutions in its arguments. It unsets
            # both selectors and restores the first saved roots.
            for name, saved in SAVED_ROOTS.items():
                if saved not in trusted:
                    trusted.discard(name)
            trusted.update(SAVED_ROOTS.values(), {"EE_DATABASE_PATH", "EE_INDEX_DIR"})
    return "isolated" if dispatched else "unresolved"


def unisolated_shell_spawn(text: str) -> int:
    if not spawns_ee(text):
        return 0
    return int(isolation_status(text) == "unisolated")


def candidate_scripts(root: Path) -> list[Path]:
    scripts_dir = root / "scripts"
    found: list[Path] = []
    if scripts_dir.is_dir():
        found.extend(sorted(scripts_dir.glob("e2e*.sh")))
        found.extend(sorted(scripts_dir.glob("e2e_overhaul/*.sh")))
        found.extend(sorted(scripts_dir.glob("e2e_lib/e2e_*.sh")))
        found.extend(sorted(scripts_dir.glob("verify-*.sh")))
        for name in ("bench.sh", "release_binary_probe.sh"):
            if (scripts_dir / name).is_file():
                found.append(scripts_dir / name)
    found.extend(sorted(root.glob("tests/e2e*.sh")))
    found.extend(sorted(root.glob(f"{DOCTOR_FIXTURES}/fm-*/*.sh")))
    found.extend(sorted(root.glob("tests/fixtures/corpus/*_seed.sh")))
    return found


def census(root: Path) -> tuple[dict[str, int], int, list[str]]:
    counts: dict[str, int] = {}
    spawn_files = 0
    unresolved: list[str] = []
    library = root / DOCTOR_FIXTURES / "lib.sh"
    helpers = fixture_setup_helpers(library.read_text(encoding="utf-8") if library.is_file() else "")
    for path in candidate_scripts(root):
        text = path.read_text(encoding="utf-8")
        relative = path.relative_to(root)
        if not spawns_ee(text, fixture=relative.parent.parent == Path(DOCTOR_FIXTURES)):
            continue
        spawn_files += 1
        status = isolation_status(text, script_dir=relative.parent, fixture_helpers=helpers)
        rel = relative.as_posix()
        if status == "unisolated":
            counts[rel] = 1
        elif status == "unresolved":
            unresolved.append(rel)
    return counts, spawn_files, unresolved


def parse_baseline(text: str) -> dict[str, int]:
    rows: dict[str, int] = {}
    for line in text.splitlines():
        line = line.strip()
        if not line or line.startswith("#"):
            continue
        count, _, path = line.partition("\t")
        rows[path.strip()] = int(count.strip())
    return rows


def ratchet_findings(actual: dict[str, int], baseline: dict[str, int]) -> list[str]:
    findings: list[str] = []
    for file in sorted(set(actual) | set(baseline)):
        now = actual.get(file, 0)
        allowed = baseline.get(file, 0)
        if now > allowed:
            findings.append(
                f"{file}: {now} un-isolated shell ee script(s), baseline allows {allowed}. "
                "Call `ee_isolate_data_dirs <root>` (from scripts/lib/ee_binary_resolution.sh "
                "or scripts/lib/e2e_tmproot.sh) before data access."
            )
        elif now < allowed:
            findings.append(
                f"{file}: baseline allows {allowed} but only {now} remain; "
                f"lower the row to {now} (shrink-only)."
            )
    return findings


def run_gate(root: Path, as_json: bool) -> int:
    try:
        actual, spawn_files, unresolved = census(root)
    except (OSError, UnicodeError) as error:
        if as_json:
            print(json.dumps({"status": "error", "reason": str(error)}))
        else:
            print(f"Cannot inspect shell scripts: {error}", file=sys.stderr)
        return 1
    total = sum(actual.values())
    baseline_path = root / BASELINE
    baseline = (
        parse_baseline(baseline_path.read_text(encoding="utf-8"))
        if baseline_path.exists()
        else {}
    )
    baseline_total = sum(baseline.values())
    findings = ratchet_findings(actual, baseline)

    report = {
        "schema": "ee.shell_spawn_isolation_ratchet.v1",
        "censusTotal": total,
        "censusFiles": len(actual),
        "spawnFiles": spawn_files,
        "unresolved": unresolved,
        "baselineTotal": baseline_total,
        "baselineFiles": len(baseline),
        "findings": findings,
    }

    if spawn_files == 0 or (baseline_total > 0 and total == 0):
        report["status"] = "fail"
        report["reason"] = "census found no shell ee spawn scripts; the scan is broken"
        if as_json:
            print(json.dumps(report, indent=2))
        else:
            print(f"FAIL: {report['reason']}", file=sys.stderr)
        return 1

    report["status"] = "fail" if findings else "pass"
    if as_json:
        print(json.dumps(report, indent=2))
    else:
        print(
            f"  census {total} un-isolated shell script(s) across {spawn_files} spawning script(s)"
        )
        print(f"  baseline {baseline_total} across {len(baseline)} file(s)")
        if findings:
            print("\nFAIL: shell spawn-isolation ratchet:", file=sys.stderr)
            for finding in findings:
                print(f"  {finding}", file=sys.stderr)
        else:
            print(
                f"Static shell ratchet passed. Indirect or unresolved scripts: {len(unresolved)}"
            )
    return 1 if findings else 0


def self_test() -> int:
    failures: list[str] = []

    def arm(label: str, ok: bool) -> None:
        print(f"  [{'ok  ' if ok else 'FAIL'}] {label}")
        if not ok:
            failures.append(label)

    cases = [
        (
            "bare $EE_BIN invocation is un-isolated",
            '#!/usr/bin/env bash\n"$EE_BIN" init --workspace "$WS" --json\n',
            1,
        ),
        (
            "sourcing the harness without initialization is insufficient",
            '#!/usr/bin/env bash\nsource "$SCRIPT_DIR/lib/e2e_harness.sh"\nharness_ee status --json\n',
            1,
        ),
        (
            "sourcing the overhaul library without epic_setup is insufficient",
            '#!/usr/bin/env bash\nsource "$SCRIPT_DIR/e2e_overhaul/lib/shared.sh"\n"$EE_BINARY" status --json\n',
            1,
        ),
        (
            "calling ee_isolate_data_dirs isolates",
            '#!/usr/bin/env bash\nsource "$SCRIPT_DIR/lib/ee_binary_resolution.sh"\nee_isolate_data_dirs "$TMP_ROOT"\n"$EE_BIN" status --json\n',
            0,
        ),
        (
            "HOME and data leave config, cache and state exposed",
            '#!/usr/bin/env bash\nexport HOME="$TMP/home"\nexport XDG_DATA_HOME="$TMP/data"\n"$EE_BIN" status --json\n',
            1,
        ),
        (
            "data and config leave HOME, cache and state exposed",
            '#!/usr/bin/env bash\nexport XDG_DATA_HOME="$TMP/data"\nexport XDG_CONFIG_HOME="$TMP/config"\n"$EE_BIN" status --json\n',
            1,
        ),
        (
            "XDG_DATA_HOME alone is NOT isolation",
            '#!/usr/bin/env bash\nexport XDG_DATA_HOME="$TMP/data"\n"$EE_BIN" status --json\n',
            1,
        ),
        (
            "EE_EMBED_DOWNLOAD alone is NOT isolation",
            '#!/usr/bin/env bash\nexport EE_EMBED_DOWNLOAD=off\n"$EE_BIN" status --json\n',
            1,
        ),
        (
            "dispatcher script without ee spawn is not counted",
            '#!/usr/bin/env bash\nbash "$SCRIPT_DIR/e2e_test.sh"\n',
            0,
        ),
    ]
    for label, text, want in cases:
        got = unisolated_shell_spawn(text)
        arm(f"{label} (expected {want}, got {got})", got == want)

    source = 'source "$DIR/lib/e2e_tmproot.sh"\n'
    setup = 'ee_isolate_data_dirs "$scratch"\n'
    spawn = '"$EE_BIN" remember sample --json\n'
    sibling = (
        'SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"\n'
        'source "$SCRIPT_DIR/agent_ergonomics_lib.sh"\n'
    )
    nested = Path("scripts/e2e_lib")
    arm("sibling setup in the E2E directory",
        isolation_status(sibling + spawn, script_dir=nested) == "isolated")
    arm("unrelated sibling cannot grant setup",
        isolation_status(sibling + spawn, script_dir=Path("scripts")) == "unisolated")
    arm("unknown sibling location cannot grant setup",
        isolation_status(sibling.split("\n", 1)[1] + spawn, script_dir=nested) == "unisolated")
    for label, prefix in (
        ("skipped", f"if false; then\n{SCRIPT_DIR_ASSIGNMENT}\nfi"),
        ("child", f"(\n{SCRIPT_DIR_ASSIGNMENT}\n)"),
        ("reassigned", f"{SCRIPT_DIR_ASSIGNMENT}\nSCRIPT_DIR=/other"),
        ("unset", f"{SCRIPT_DIR_ASSIGNMENT}\nunset SCRIPT_DIR"),
    ):
        script = prefix + '\nsource "$SCRIPT_DIR/agent_ergonomics_lib.sh"\n' + spawn
        arm(f"{label} directory cannot grant sibling setup",
            isolation_status(script, script_dir=nested) == "unisolated")
    fresh = 'env -i HOME="$root" XDG_CONFIG_HOME=/b XDG_CACHE_HOME=/c XDG_STATE_HOME=/d XDG_DATA_HOME=/e '
    arm("clean environment supplies its own roots for review",
        isolation_status(fresh + spawn) == "unresolved")
    arm("clean environment does not protect the parent",
        isolation_status(fresh + spawn + spawn) == "unisolated")
    arm("empty replacement loses a root",
        isolation_status(fresh + 'HOME="" ' + spawn) == "unisolated")
    harness = 'source "$DIR/lib/e2e_harness.sh"\n'
    temporary = "with_temp_workspace WS\n"
    finish = "end_temp_workspace\n"
    arm("temporary workspace protects its own commands",
        isolation_status(harness + temporary + spawn + finish) == "isolated")
    arm("teardown can restore the caller's roots",
        isolation_status(harness + temporary + spawn + finish + spawn) == "unisolated")
    arm("multiple workspaces share the first saved environment",
        isolation_status(harness + temporary + temporary + finish + spawn) == "unisolated")
    arm("conditional teardown can lose isolation",
        isolation_status(harness + temporary + "if true; then end_temp_workspace; fi\n" + spawn)
        == "unisolated")
    arm("teardown arguments run before restoration",
        isolation_status(harness + temporary + spawn + 'end_temp_workspace "$(env -u HOME ee status)"')
        == "unisolated")
    arm("a protected parent remains protected after teardown",
        isolation_status(harness + "harness_init sample\n" + temporary + finish + spawn) == "isolated")
    arm("a fresh cycle saves the new parent",
        isolation_status(harness + temporary + finish + setup + temporary + finish + spawn)
        == "isolated")
    arm("teardown can restore a runtime redirect",
        isolation_status(harness + setup + "export XDG_RUNTIME_DIR=/other\n" + temporary + finish + spawn)
        == "unresolved")
    profile = harness + setup + "export EE_PROFILE=custom\n" + temporary
    arm("temporary setup clears the profile", isolation_status(profile + spawn) == "isolated")
    arm("teardown restores a profile override",
        isolation_status(profile + finish + spawn) == "unresolved")
    cache = harness + setup + "export EE_L2_PACK_CACHE_DIR=/other\n" + temporary
    arm("temporary setup isolates the pack cache", isolation_status(cache + spawn) == "isolated")
    arm("teardown restores a pack cache redirect",
        isolation_status(cache + finish + spawn) == "unresolved")
    reader = 'read_pack() { "$EE_BIN" pack query; }\n'
    capture = 'result="$(read_pack "$query")"\n'
    prepare = source + "prepare() { " + setup.strip() + "; }\n"
    scenario = (
        'dispatch() {\ncase "$1" in\nread|show) read_pack ;;\nesac\n}\n'
        'if ! dispatch "$mode"; then\nexit 1\nfi\n'
    )
    exports = "".join(f'export {name}="$scratch/{name}"\n' for name in sorted(ROOTS))
    for label, script in (
        ("prefix", exports.replace("export HOME=", "export HOST_HOME=") + spawn),
        ("inherited home", exports.replace("$scratch/HOME", "$HOME") + spawn),
        ("comment", source + "true # " + setup + spawn),
        ("literal", source + "echo " + setup + spawn),
        ("late export", spawn + exports),
        ("late initialization", source + spawn + setup),
        ("unsourced helper", setup + spawn),
        ("uncalled function", source + "prepare() {\n" + setup + "}\n" + spawn),
        ("conditional setup", source + "if test -n x; then\n" + setup + "fi\n" + spawn),
        ("lost state root", source + setup + "unset XDG_STATE_HOME\n" + spawn),
        ("quoted unset", source + setup + "unset -v 'HOME'\n" + spawn),
        ("appending to a root", source + setup + 'export HOME+="/other"\n' + spawn),
        ("export removed", source + setup + 'export -n "XDG_DATA_HOME"\n' + spawn),
        ("quoted export assignment", source + setup + 'export "HOME="\n' + spawn),
        ("export option terminator", source + setup + "export -- XDG_STATE_HOME=\n" + spawn),
        ("inline unset", source + setup + "if true; then unset HOME; fi\n" + spawn),
        ("inline else", source + setup + "if false; then true; else HOME=; fi\n" + spawn),
        ("inline condition", source + setup + "if ! unset HOME; then true; fi\n" + spawn),
        ("inline loop", source + setup + 'for i in x; do export -n "HOME"; done\n' + spawn),
        ("inline case", source + setup + 'case x in\nx|y) unset HOME; true ;;\nesac\n' + spawn),
        ("single-line case", source + setup + "case x in x) unset HOME ;; esac\n" + spawn),
        ("multiline case", source + setup + 'case x in\n"x" | y) unset HOME\n;;\nesac\n' + spawn),
        ("case setup cannot protect a sibling", prepare + "case x in\ny)\nprepare\n;;\nx) ee status ;;\nesac\n"),
        ("case source cannot authorize a sibling",
         "case x in\ny)\n" + source + ";;\nx)\n" + setup + spawn + ";;\nesac\n"),
        ("nested case loses root", source + setup + "case x in\nx)\ncase y in y) unset HOME ;; esac\n;;\nesac\n" + spawn),
        ("case loss survives later arms", source + setup + "case x in\nx) unset HOME ;; y) true ;;\nesac\n" + spawn),
        ("case fallthrough carries unset", source + setup + "case x in x) unset HOME ;& y) ee status ;; esac"),
        ("case retest carries unset", source + setup + "case x in x) unset HOME ;;& [xy]) ee status ;; esac"),
        ("case retest skips an arm", source + setup + "case x in x) unset HOME ;;& y) : ;; [xy]) ee status ;; esac"),
        ("case retest skips setup", prepare + "prepare\ncase x in x) unset HOME ;;& y) prepare ;; z) : ;; x) ee status ;; esac"),
        ("skipped fallthrough setup", prepare + "case x in y) prepare ;& x) ee status ;; esac"),
        ("skipped piped condition", prepare + "if true | false; then prepare; fi\n" + spawn),
        ("shadowed root", source + setup + 'run() { local HOME=""; ee status; }\nrun\n'),
        ("unset after command", source + setup + "true; unset HOME\n" + spawn),
        ("conditional loss", source + setup + "test -n x && unset HOME\n" + spawn),
        ("cleared before launch", source + setup + "export HOME=; " + spawn),
        ("skippable setup", prepare + "true || prepare\n" + spawn),
        (
            "root lost on one path",
            source + setup + "if test -n x; then\nunset HOME\nfi\n" + spawn,
        ),
        ("resolved binary", '"$EE_BIN_RESOLVED" version --json'),
        ("absolute binary", '"${EE_BIN_ABS}" version --json'),
        ("early captured call before safe call", reader + capture + source + setup + spawn),
        ("nested capture", reader + "ask() { local answer=$(read_pack); }\nask\n"),
        (
            "subshell setup cannot isolate the parent",
            source + "prepare() {\n" + setup + "}\nresult=$(prepare)\n" + spawn,
        ),
        ("empty env args", 'env ${env_args[@]+"${env_args[@]}"} "$EE_BIN" status'),
        ("early substitution", source + 'result="$("$EE_BIN" status)"\n' + setup),
        ("setup argument", source + 'ee_isolate_data_dirs "$(ee status)"\n'),
        ("no argument", source + "ee_isolate_data_dirs # scratch\n" + spawn),
        ("background setup", source + "ee_isolate_data_dirs tmp &\n" + spawn),
        ("background helper", prepare + "prepare &\n" + spawn),
        ("background AND list", prepare + "prepare&&true&\n" + spawn),
        ("background OR list", prepare + "prepare || exit 3 &\n" + spawn),
        ("background unset reaches reader", prepare + "prepare; unset HOME && ee status & wait\n"),
        ("background loss before pipe", prepare + "prepare; true && unset HOME && ee status | cat & wait\n"),
        ("substitution before background", prepare + 'prepare "$(echo ok)" &\n' + spawn),
        ("redirected background helper", prepare + "prepare 2>&1 &\n" + spawn),
        ("redirected pipeline", prepare + "prepare >out 2>&1 | cat\n" + spawn),
        ("quoted argument before background", prepare + "prepare '#tag' &\n" + spawn),
        ("commented inherited export", source + setup + 'export HOME="$HOME" # inherited\n' + spawn),
        ("inherited path with spaces", source + setup + 'export HOME="$HOME/real state"\n' + spawn),
        ("later export on same line", source + setup + 'export NOTE=1 HOME="$HOME/real state"\n' + spawn),
        ("cleared root", source + setup + 'HOME=\n' + spawn),
        ("early quoted override", 'env HOME="/tmp/shared home" ' + spawn + source + setup + spawn),
        ("expansion on function header", 'run() { echo ${HOME}\nee status\n}\nrun\n' + source + setup + spawn),
        ("piped helper", prepare + "prepare tmp | cat\n" + spawn),
        ("piped reader", reader + "read_pack | cat\n" + source + setup + spawn),
        ("adjacent pipeline", reader + "read_pack|cat\n" + source + setup + spawn),
        ("adjacent background", reader + "read_pack&\n" + source + setup + spawn),
        ("first command on function header", 'run() { ee status\n}\nrun\n' + source + setup + spawn),
        ("sourcing the harness alone", 'source "$DIR/lib/e2e_harness.sh"\n' + spawn),
        (
            "second call after lost root",
            source + setup + "run() { ee status; }\nrun\nunset HOME\nrun\n",
        ),
        ("bare command", "ee init --workspace ."),
        ("condition calls reader", reader + "if read_pack; then\ntrue\nfi\n"),
        ("case dispatch before setup", reader + source + scenario + setup),
        (
            "skipped case cannot establish setup",
            source + "prepare() { " + setup.strip() + '; }\ncase "$1" in\nx) prepare ;;\nesac\n' + spawn,
        ),
        (
            "case can unset a root",
            source + setup + 'clear_root() { unset HOME; }\ncase "$1" in\nx) clear_root ;;\nesac\n' + spawn,
        ),
        (
            "nested branch preserves a later unset",
            source + setup + 'clear_root() {\nif true; then\ntrue\nfi\nunset HOME\n}\n'
            'case "$1" in\nx) clear_root ;;\nesac\n' + spawn,
        ),
    ):
        arm(label, isolation_status(script) == "unisolated")
    for label, script in (
        ("five exported roots", exports + spawn),
        ("captured call after setup", reader + source + setup + capture),
        ("condition and case dispatch after setup", reader + source + setup + scenario),
        ("literal capture", reader + "text='$(read_pack)'\n" + source + setup + spawn),
        (
            "subshell unset cannot change parent",
            source + setup + "clear_root() { unset HOME; }\nresult=$(clear_root)\n" + spawn,
        ),
        ("called function", source + "prepare() {\n" + setup + "}\nprepare\n" + spawn),
        ("foreground helper", prepare + "prepare || exit 3\n" + spawn),
        ("foreground before background list", prepare + "prepare; true &\n" + spawn),
        ("setup reaches background reader", prepare + "prepare && ee status & wait\n"),
        ("pipeline unset stays local in background", prepare + "prepare; unset HOME | ee status & wait\n"),
        ("foreground before pipeline", prepare + "prepare && true | cat\n" + spawn),
        ("inline launch after setup", prepare + "if true; then prepare; ee status; fi\n"),
        ("pipeline unset in condition", source + setup + "if unset HOME | true; then true; fi\n" + spawn),
        ("case setup reaches same arm", prepare + "case x in\nx|y) prepare\nee status ;;\nesac\n"),
        ("glob arm setup reaches launch", prepare + 'case x in [a-z] | "y"*) prepare; (ee status) ;; esac'),
        ("isolated subshell", source + setup + "(ee)"),
        ("case pipeline stays local", source + setup + "case x in\nx|y) unset HOME | cat\n;;\nesac\n" + spawn),
        ("case loss stays out of sibling", source + setup + "case x in y) unset HOME ;; x) ee status ;; esac\n"),
        ("unconditional fallthrough ends at next terminator",
         source + setup + "case x in y) unset HOME ;& z) : ;; x) ee status ;; esac"),
        ("quoted case separator", prepare + 'case x in\nx) prepare; echo ";;"; ee status ;;\nesac\n'),
        ("bare export keeps value", source + setup + 'export "HOME" NOTE="XDG_DATA_HOME="\n' + spawn),
        ("same-line setup and launch", prepare + "prepare; " + spawn),
        ("quoted separator", prepare + 'prepare; echo "; unset HOME" # ; unset HOME\n' + spawn),
        ("redirected helper", prepare + "prepare 2>&1\n" + spawn),
        ("quoted control characters", prepare + "prepare '&' \"|\" # &\n" + spawn),
        ("escaped ampersand", prepare + "prepare \\&\n" + spawn),
        ("background unset", source + setup + "clear_root() { unset HOME; }\nclear_root &\n" + spawn),
        ("harness storage helper", 'source "$DIR/lib/e2e_harness.sh"\n' + setup + spawn),
        (
            "initialized harness",
            'source "$DIR/e2e_lib.sh"\nharness_init case\n' + spawn,
        ),
        ("overhaul setup", 'source "$DIR/lib/shared.sh"\nepic_setup case\n' + spawn),
    ):
        arm(label, isolation_status(script) == "isolated")
    for script in (
        "if false; then true; else ee status; fi",
        "while ee status; do break; done",
        "until ee status; do break; done",
        "for x in one; do ee status; done",
        "case one in\none|two) ee status ;;\nesac",
        'case "$1" in "one" | two) ee status ;; esac',
        "case x in [[:alpha:]]) ee status ;; esac",
        'case x in "$prefix"*) ee status ;; esac',
        r"case x in y\)|x) ee status ;; esac",
        'case ${1:-two words} in $pattern) ee status ;; esac',
        "(ee)",
        "(ee status)",
        "(ee) # comment",
        "(ee) 2>log",
        '(ee)>out',
        'if ( "$(pwd)"/"ee" ); then true; fi',
        'case x in\n(x|y) ee status ;;\nesac',
        "read_pack() { ee status; }\nread_pack",
        "read_pack() { if ee status; then true; fi; }\nread_pack",
    ):
        arm(f"inventory inline launch in {script.splitlines()[0]}", unisolated_shell_spawn(script) == 1)
    arm("control words inside prose are inert", not spawns_ee('echo "while ee runs, do ee setup"'))
    arm(
        "indirect invocation stays unresolved",
        isolation_status('runner "$EE_BIN"') == "unresolved",
    )
    driver = 'exec python3 - "$REPO_ROOT" "$EE_BIN_ARG" <<\'PY\'\nrun_probe()\nPY\n'
    arm("Python binary handoff stays in inventory",
        spawns_ee(driver) and isolation_status(driver) == "unresolved")
    arm("a log description alone is not a launch", not spawns_ee('command="resolve ee binary"'))
    fixture_dir = Path(DOCTOR_FIXTURES) / "fm-example"
    fixture_source = SCRIPT_DIR_ASSIGNMENT + '\n. "$SCRIPT_DIR/../lib.sh"\n'
    fixture_setup = 'doctor_fixture_prepare_target "$target"\n'
    fixture_assert = 'doctor_fixture_isolate "$target"\n'
    helpers = fixture_setup_helpers(
        source + 'doctor_fixture_prepare_target() { doctor_fixture_isolate "$1"; }\n'
        'doctor_fixture_isolate() { ee_isolate_data_dirs "$1"; }\n'
    )
    arm("verified Doctor helpers include the nested call",
        helpers == {"doctor_fixture_prepare_target", "doctor_fixture_isolate"})
    for body in ('mkdir -p "$1"', 'out=$(ee_isolate_data_dirs "$1")',
                 'ee doctor; ee_isolate_data_dirs "$1"'):
        arm(f"ineffective Doctor helper {body!r}",
            not fixture_setup_helpers(source + 'doctor_fixture_prepare_target() { ' + body + '; }\n'))

    def fixture_status(script: str) -> str:
        return isolation_status(script, script_dir=fixture_dir, fixture_helpers=helpers)

    for call in (
        '"$ee_bin" init',
        '"${EE_DOCTOR_FIXTURE_BINARY:-ee}" doctor',
        'doctor_fixture_seed_image "$FM" "$target"',
        'doctor_fixture_healthy_store "$FM" "$target" "$ee_bin"',
        'doctor_fixture_assert_report_only "$FM" cass EE-E507 full -',
    ):
        arm(f"inventory Doctor entry {call}", spawns_ee(call, fixture=True))
        arm(f"Doctor entry needs setup before {call}",
            fixture_status(fixture_source + call + "\n" + fixture_setup) == "unisolated")
        arm(f"Doctor entry has a prepared target before {call}",
            fixture_status(fixture_source + fixture_setup + call) == "isolated")
    conditioned = 'doctor_fixture_under_condition "$src" "$target" "$EE_BIN" doctor'
    arm("condition wrapper needs setup and remains indirect",
        fixture_status(conditioned) == "unisolated"
        and fixture_status(fixture_source + fixture_setup + conditioned) == "unresolved")
    handoff = 'exec "$@"'
    inline_source = '. "$(dirname "${BASH_SOURCE[0]}")/../lib.sh"\n'
    arm("fixture handoff is a launch only in its fixture context",
        spawns_ee(handoff, fixture=True) and not spawns_ee(handoff))
    arm("handed-off commands require isolation even when the executable is unknown",
        fixture_status(inline_source + handoff) == "unisolated")
    arm("protected condition handoff stays dynamic",
        fixture_status(inline_source + fixture_assert + handoff) == "unresolved")
    arm("forwarding argv to br is not a second launch",
        not spawns_ee('env -i HOME="$base" "$br_bin" "$@"', fixture=True))
    arm("env clearing prior isolation still exposes a forwarded command",
        fixture_status(fixture_source + fixture_assert + 'env -i "$@"') == "unisolated")
    arm("loading the library alone does not protect a fixture",
        fixture_status(fixture_source + 'ee doctor') == "unisolated")
    arm("a library without an effective helper does not protect a fixture",
        isolation_status(fixture_source + fixture_setup + 'ee doctor',
                         script_dir=fixture_dir) == "unisolated")
    arm("a sibling library outside the fixture tree cannot authorize a launch",
        isolation_status(fixture_source + fixture_assert + 'ee doctor',
                         script_dir=Path("tests/other/fm-example"), fixture_helpers=helpers) == "unisolated")
    for prefix in (
        'SCRIPT_DIR=/elsewhere\n. "$SCRIPT_DIR/../lib.sh"\n' + fixture_assert,
        fixture_source + 'if ok; then ' + fixture_setup + 'fi\n',
        fixture_source + 'ignored=$(doctor_fixture_isolate "$target")\n',
        fixture_source + 'doctor_fixture_isolate() { true; }\n' + fixture_assert,
    ):
        arm("unverified Doctor setup cannot protect the caller " + repr(prefix),
            fixture_status(prefix + '"$ee_bin" doctor') == "unisolated")
    arm("fixture-specific selectors require a runtime check",
        fixture_status(fixture_source + fixture_assert + '. "$base/env.sh"\nee doctor') == "unresolved")
    for command in (
        "exec ./ee status",
        'command -- "/tmp/test bin/ee" status',
        "'/tmp/a b'/ee status",
        '"$ROOT/bin/ee" status',
        '"$ROOT"/"ee" status',
        '"/tmp/a=b/ee" status',
        r'./e\e status',
        'result=$("$ROOT"/"ee" status)',
        'result=`"$ROOT"/ee`',
        'printf "%s" "`./ee status`"',
        '2>errors ./ee status',
        'command 3>&2 -- ./ee status',
        'env -u 2>errors OTHER ./ee status',
        'ee_global capabilities --json',
        'ee_in_workspace "$workspace" status',
        "result=$(/usr/local/bin/ee)",
        "./target/release/ee>result",
    ):
        arm(f"direct path launch {command!r}", unisolated_shell_spawn(command) == 1)
        arm(f"protected path launch {command!r}",
            isolation_status(source + setup + command) == "isolated")
    for command in (
        'echo "/tmp/test bin/ee" status',
        'export BIN=/bin/ee',
        'env "NOTE=/bin/ee" echo sample',
        'env -C/tmp/ee echo sample',
        'env -u /tmp/ee echo sample',
        "exec ./ee-helper status",
        'echo "text; env -u HOME ./ee status"',
        "echo '$(env -u HOME ./ee status)'",
        'echo "text" # $(env -u HOME ./ee status)',
        r'echo text\; env -u HOME ./ee status',
        r'echo "\$(env -u HOME ./ee status)"',
        'filter="ok && ee_global status"',
        'env NOTE="$root"/"ee" echo sample',
        'env "DIR=/a=b/ee" echo sample',
        'env -C"$ROOT"/"ee" echo sample',
        'echo ok 2>./ee',
        'env -u HOME > "$root"/ee echo ok',
        'env -u HOME ./ee2>log',
        'env -u HOME "2>log" ./ee',
        'echo "2>&1 env -u HOME ./ee"',
        'echo "<(env -u HOME ./ee)"',
        "echo '>(env -u HOME ./ee)'",
        "echo '`env -u HOME ./ee`'",
        'echo $((ee))',
        '((ee))',
        'words=(ee status)',
        "echo '(unset HOME; ./ee)'",
        'echo "$(echo "example; unset HOME; ./ee")"',
        r'echo \`env -u HOME ./ee\`',
    ):
        arm(f"path outside command position {command!r}", not spawns_ee(command))
    for command in (
        "env -u HOME ee status",
        'env -u HOME "$ROOT/bin/ee" status',
        'env -u HOME "$ROOT"/"ee" status',
        'env -u HOME ./e"e">output',
        'result="$(env -u HOME "$(pwd)"/"ee" status)"',
        'echo "$(printf ok; env -u HOME ./ee status)"',
        '2>/dev/null env -u HOME "$root"/ee status',
        'env -u HOME 2>&1 ./ee',
        'env -u HOME &>>"file name" ./ee',
        'env -u HOME 3<>input ./ee',
        'env -u HOME >|output ./ee',
        'cat <(env -u HOME ./ee)',
        './ee > >(env -u HOME ./ee)',
        'env -u HOME 2> >(cat) ./ee',
        'env -u 2>errors HOME ./ee',
        'env 2>&1 -u HOME ./ee',
        'result=`env -u HOME ./ee`',
        'echo "`env -u HOME ./ee status`"',
        '2>errors unset HOME\n./ee',
        '2>$(printf /dev/null) unset HOME\n./ee',
        '2> >(cat) unset HOME\n./ee',
        'out=$(unset HOME; ./ee)',
        '(unset HOME; ./ee)',
        '( unset HOME && (./ee) )',
        'true && (unset HOME; ./ee) | cat',
        'if (unset HOME; ./ee); then :; fi',
        '(case x in x) unset HOME; ./ee;; esac)',
        '(\ncase x in\ny) : ;;\nx|z) unset HOME; ./ee;;\nesac\n)',
        'echo "$(case x in x) unset HOME; ./ee;; esac)"',
        'cat <(case x in (x) unset HOME; ./ee;; esac)',
        '(\nunset HOME # ignore )\n./ee\n)',
        'echo "$(unset HOME\n./ee)"',
        'cat <(unset HOME\n./ee)',
        'out=`unset HOME; ./ee`',
        'echo "$(unset HOME && ./ee)"',
        'echo "$(echo "a;b"; unset HOME; echo "$(./ee)")"',
        'cat <(unset HOME; ./ee)',
        'echo ok > >(unset XDG_DATA_HOME; ./ee)',
        'out="$(\nunset HOME\n./ee\n)"',
        'echo $((1 + $(env -u HOME ./ee)))',
        'unset HOME && echo "$(./ee)" & wait',
        'echo "$(unset HOME && ./ee & wait)"',
        'unset HOME && ./ee & wait',
        'export HOME="$(printf %s "$HOME")"\n./ee',
        'ee_isolate_data_dirs "$(env -u HOME ./ee)"',
        'ee_isolate_data_dirs "$root" 2> >(env -u HOME ./ee)',
        'run_ee() { ./ee status; }\nrun_ee "$(env -u HOME ./ee)"',
        r"echo '\' && env -u HOME ./ee status",
        "env -S 'env -u HOME ./ee status'",
        "env -i ./target/release/ee status",
        'env HOME="" ./ee',
        "env env -u HOME ee status",
        "env -- /usr/bin/env -uHOME ee status",
        "env HOME=/other 'env' -u HOME ee status",
        "env -u env env -u XDG_STATE_HOME ee status",
        "env -S 'env -u HOME' ee status",
        r"env -S 'env\_-u\_HOME\_ee\_status'",
        "env HOME=/a XDG_CONFIG_HOME=/b XDG_CACHE_HOME=/c XDG_STATE_HOME=/d XDG_DATA_HOME=/e env -i ee status",
        "env HOME=/a XDG_CONFIG_HOME=/b XDG_CACHE_HOME=/c XDG_STATE_HOME=/d XDG_DATA_HOME=/e env -iuNOTE ee status",
        "/usr/bin/env -u HOME ee status",
        'command "/bin/env" -u HOME ee status',
        "'env' -u HOME ee status",
        "env -iuEE_AGENT_NAME ee status",
        "env -iu HOME ee status",
        "env -u ee -u HOME ee status",
        'env -C "$root" -u HOME ee status',
        "env --chdir=ee -u HOME ee status",
        'env "-u" HOME ee status',
        "env -u'HOM'E ee status",
        'env "--unset=XDG_STATE_HOME" ee status',
        "env '-'i ee status",
        'env -u HOME "NOTE=text with spaces" ee status',
        'env -S "-u HOME ee status"',
        'env -S "  -u HOME  " ee status',
        'env -S "" -u HOME ee status',
        'env --split-string="-u HOME" ee status',
        "env -i ee status",
        "command env --ignore-environment ee status",
        "env --unset=XDG_STATE_HOME -- ee status",
        "env -u EE_AGENT_NAME -u 'XDG_CONFIG_HOME' ee status",
        "HOME=/other env -uHOME ee status",
        "if ! env -u HOME ee status; then true; fi",
        'result="$(env -u HOME ee status)"',
        "env -u \\\n  XDG_DATA_HOME \\\n  ee status",
        "unset \\\n  XDG_CACHE_HOME\nee status",
        "unse\\\nt HOME\nee status",
    ):
        arm(f"root lost at {command!r}", spawns_ee(command) and
            isolation_status(source + setup + spawn + command) == "unisolated")
    for command in (
        "env -u HOME HOME=/other ee status",
        "env -u HOME env HOME=/other ee status",
        "env env EE_CASS_BINARY=/other ee import cass",
        "env -u CASS_DB_PATH env CASS_DB_PATH=/other ee import cass",
        '"/usr/bin/env" EE_DATABASE_PATH=/other ee status',
        'env "$name=$value" ee status',
        'env {NOTE=x,EE_DATABASE_PATH=/other} ee status',
        'env {XDG_DATA_HOME,NOTE}=/other ee status',
        'env -S "CASS_DATA_DIR=/other" ee import cass',
        'env -S"NOTE=x ee status"',
        'env --split-string="NOTE=x ee status"',
        'CASS_DB_PATH=/other ee import cass',
        'env NOTE=$text ee status',
        'env NOTE=prefix${text}/tail ee status',
        'env NOTE="${args[@]}" ee status',
        'env "NOTE=$@" ee status',
        'env "NOTE=${@}" ee status',
        'env NOTE=`make_args` ee status',
        'env NOTE=`echo word EE_DATABASE_PATH=/other` ee status',
        'env NOTE=$(printf "%s" "$text") ee status',
        r'env NOTE="\\$@" ee status',
        'env -u "$name" ee status',
        'env "${args[@]}" ee status',
        'env -C "$other" ee status',
        "env -u EE_AGENT_NAME EE_DATABASE_PATH=/other ee status",
        'env "EE_DATABASE_PATH"=/other ee status',
        'env EE_"DATABASE_PATH"=/other ee status',
        'env "--" EE_INDEX_DIR"=/other index" ee status',
        "env HOME=/other \\\n  ee status",
        "EE_INDEX_DIR=/other \\\n  command env -- ee status",
    ):
        arm(f"review redirected launch {command!r}",
            isolation_status(source + setup + spawn + command) == "unresolved")
    arm("unrelated env option preserves roots",
        isolation_status(source + setup + "env -u EE_AGENT_NAME \\\n  ee status") == "isolated")
    arm("env prose is inert", not spawns_ee('echo "env -i ee status"'))
    arm("env command arguments are inert", not spawns_ee('env NOTE=a echo ee status'))
    arm("absolute env command arguments are inert", not spawns_ee('/usr/bin/env echo ee status'))
    arm("env operand is inert", not spawns_ee('env -u ee echo sample'))
    arm("env split-string echo is inert", not spawns_ee('env -S "echo ee status"'))
    arm("nested env operand is inert", not spawns_ee("env env -u ee echo sample"))
    arm("nested env command arguments are inert", not spawns_ee("env env echo ee status"))
    arm("split-string quoted separator belongs to the argument",
        not spawns_ee(r"""env -S 'echo "arg\_ee" status'"""))
    arm("inner unset cancels outer redirect",
        isolation_status(source + setup + "env CASS_DB_PATH=/other env -u CASS_DB_PATH ee status")
        == "isolated")
    arm("unquoted capture counts as a launch",
        isolation_status(source + setup + 'result=$(ee_workspace status)') == "isolated")
    capture = 'result=$(EE_WORKSPACE="$other" "$EE_BINARY" status)'
    arm("capture assigns the redirect to the inner launch exactly once",
        list(launches(capture)) == [({"EE_WORKSPACE"}, set(), set(), False, False)]
        and isolation_status(source + setup + spawn + capture) == "unresolved")
    arm("unquoted capture loses HOME",
        isolation_status(source + setup + spawn + 'result=$(/usr/bin/env -u HOME ee status)')
        == "unisolated")
    arm("a child redirect reaches a local wrapper",
        isolation_status(reader + source + setup + 'echo "$(export EE_PROFILE=other; read_pack)"')
        == "unresolved")
    arm("a child unset reaches a local wrapper",
        isolation_status(reader + source + setup + 'echo "$(unset HOME; read_pack)"')
        == "unisolated")
    for command in (
        'out=$(ee_isolate_data_dirs "$scratch"; ./ee)',
        'out="$(\nee_isolate_data_dirs "$scratch"\n./ee\n)"',
        'cat <(ee_isolate_data_dirs "$scratch"; ./ee)',
        '(ee_isolate_data_dirs "$scratch"; ./ee)',
        '(\nee_isolate_data_dirs "$scratch"\n./ee\n)',
        'echo "$(\nee_isolate_data_dirs "$scratch"\n./ee\n)"',
        'cat <(\nee_isolate_data_dirs "$scratch"\n./ee\n)',
    ):
        arm(f"child establishes its own roots {command!r}",
            isolation_status(source + command) == "isolated")
        arm(f"child cannot set up parent {command!r}",
            isolation_status(source + command + "\n" + spawn) == "unisolated")
    for command in (
        'echo "$(unset HOME)$(./ee)"',
        'echo "$(echo "a; unset HOME"; ./ee)"',
        'out="$(\nunset HOME\n)"\n./ee',
        '(\nunset HOME\n)\n./ee',
        'echo "$(\nunset HOME\n)"\n./ee',
        'cat <(\nunset HOME\n)\n./ee',
        '(unset HOME; true); (./ee)',
        '(case x in x) unset HOME;; esac); ./ee',
        'echo "$(echo case x in x)"; ./ee',
        'out=$(unset HOME; ee_isolate_data_dirs "$scratch"; ./ee)',
        'echo "$(unset HOME | cat; ./ee)"',
    ):
        arm(f"child scope retains isolation {command!r}",
            isolation_status(source + setup + command) == "isolated")
    for assignment in (
        'NOTE="{x,EE_DATABASE_PATH=/other}"',
        'NOTE="$text"', "NOTE='$text'", r'NOTE=\$text', 'NOTE="$*"', 'NOTE="${args[*]}"',
        r'NOTE="\$@"', 'NOTE="$(printf "%s" "$text")"',
    ):
        arm(f"single env value preserves roots {assignment!r}",
            isolation_status(source + setup + f'/usr/bin/env {assignment} ee status') == "isolated")
    arm("shell assignment before env is not subject to word splitting",
        isolation_status(source + setup + 'NOTE=$text env ee status') == "isolated")
    arm("env unsets a temporary storage override",
        isolation_status(source + setup + 'EE_DATABASE_PATH=/other env "-u" EE_DATABASE_PATH ' + spawn)
        == "isolated")
    arm("a comment cannot continue over an unset",
        isolation_status(source + setup + "echo ok # \\\nunset HOME\n" + spawn) == "unisolated")
    arm("escaped backslash cannot continue over an unset",
        isolation_status(source + setup + "echo \\\\\nunset HOME\n" + spawn) == "unisolated")
    arm("heredoc text cannot continue through its delimiter",
        isolation_status(source + setup + "cat <<'EOF'\ntext \\\nEOF\nunset HOME\n" + spawn) == "unisolated")
    for key in ("HOME", "XDG_DATA_HOME", "EE_DATABASE_PATH", "EE_INDEX_DIR"):
        override = f'env {key}="$alternate" '
        arm(f"command override of {key} needs inspection",
            isolation_status(source + setup + override + spawn) == "unresolved")
        arm(f"nested override of {key} needs inspection",
            isolation_status(reader.replace('"$EE_BIN"', override + '"$EE_BIN"') + source + setup + capture)
            == "unresolved")
    arm("unrelated command settings preserve the isolated store",
        isolation_status(source + setup + "env NO_COLOR=1 " + spawn) == "isolated")
    arm("assignment text in an unrelated value is inert",
        isolation_status(source + setup + 'env NOTE="safe HOME=test" ' + spawn) == "isolated")
    arm("a quoted env argument is still one assignment",
        isolation_status(source + setup + 'env "NOTE=safe HOME=test" ' + spawn) == "isolated")
    arm("standalone quoted export keeps the scratch path",
        isolation_status(exports.replace("$scratch/HOME", "$scratch/test home") + spawn) == "isolated")
    for label, prefix in (
        ("quoted spaces", 'env HOME="/tmp/shared home" '),
        ("double quoted env argument", 'env "EE_DATABASE_PATH=$other/store.db" '),
        ("single quoted env argument", "env 'EE_INDEX_DIR=other index' "),
        ("quoted restored root", 'env -u HOME "HOME=$alternate" '),
        ("appended export", 'export EE_DATABASE_PATH+="$other/store.db"\n'),
        ("appended quoted export", 'export "EE_INDEX_DIR+=$other"\n'),
        ("escaped space", "XDG_CONFIG_HOME=/tmp/other\\ dir "),
        ("empty value", "HOME= "),
        ("second invocation", "ee status; env EE_INDEX_DIR=/tmp/index "),
    ):
        arm(f"command override with {label} needs inspection",
            isolation_status(source + setup + spawn + prefix + spawn) == "unresolved")
    arm("override cannot mask an earlier unsafe command",
        isolation_status(spawn + source + setup + 'HOME="$alternate" ' + spawn) == "unisolated")
    redirect = 'export EE_DATABASE_PATH="$external/store.db"\n'
    for key in sorted(REDIRECTS):
        arm(f"exported {key} can redirect a later launch",
            isolation_status(source + setup + f'export {key}="$other"\n' + spawn) == "unresolved")
    for label, body in (
        ("conditional redirect", "if test -n x; then " + redirect + "fi\n" + spawn),
        ("captured redirect", reader + redirect + capture),
        ("unset function leaves exported path", redirect + "unset -f EE_DATABASE_PATH\n" + spawn),
        ("temporary unset leaves parent path", redirect + "env -u EE_DATABASE_PATH " + spawn + spawn),
        ("later unset cannot erase use", redirect + spawn + "unset EE_DATABASE_PATH\n"),
        ("default runtime can be shared", "env -u XDG_RUNTIME_DIR " + spawn),
    ):
        arm(label, isolation_status(source + setup + body) == "unresolved")
    for label, body in (
        ("helper clears prior redirect", redirect + setup + spawn),
        ("explicit unset", redirect + "unset -v EE_DATABASE_PATH\n" + spawn),
        ("child-only unset", redirect + "env -u EE_DATABASE_PATH " + spawn),
        ("later export has no child", spawn + redirect),
        ("background redirect stays local", redirect.rstrip() + " &\n" + spawn),
    ):
        arm(label, isolation_status(source + setup + body) == "isolated")

    arm(
        "a file ABOVE its baseline row fails",
        len(ratchet_findings({"scripts/e2e_a.sh": 1}, {})) == 1,
    )
    arm(
        "a baseline row ABOVE reality fails (must be lowered)",
        len(ratchet_findings({}, {"scripts/e2e_a.sh": 1})) == 1,
    )
    arm(
        "equal counts produce no finding",
        ratchet_findings({}, {}) == [],
    )

    if failures:
        print(f"\n{len(failures)} self-test arm(s) failed", file=sys.stderr)
        return 1
    print("\nAll self-test arms passed.")
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--json", action="store_true")
    parser.add_argument("--self-test", action="store_true")
    parser.add_argument("--root", default=None)
    args = parser.parse_args()
    if args.self_test:
        return self_test()
    root = Path(args.root) if args.root else Path(__file__).resolve().parent.parent
    return run_gate(root, args.json)


if __name__ == "__main__":
    sys.exit(main())
