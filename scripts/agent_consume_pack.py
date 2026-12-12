#!/usr/bin/env python3
import argparse
import json
import re
import subprocess
import sys
from collections.abc import Mapping


MALFORMED_RESPONSE_CODE = "malformed_pack_response"


def error_comment(code):
    if not isinstance(code, str) or not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9_.-]{0,127}", code):
        code = "unknown"
    return f"<!-- ee error: {code} -->"


def error_code(response):
    if not isinstance(response, Mapping):
        return MALFORMED_RESPONSE_CODE
    error = response.get("error", {})
    if isinstance(error, Mapping):
        return error.get("code", "unknown")
    return "unknown"


def valid_identifier(value, prefix=""):
    return (isinstance(value, str) and value.startswith(prefix)
            and len(value) > len(prefix) and value.isprintable()
            and not any(c.isspace() for c in value))


def item_identity(item):
    # Legacy minimal items can omit an ID. A typed item must identify exactly
    # one entity, or feedback could be attached to a different selection.
    kind = item.get("entityKind")
    span_fields = ("sessionId", "startLine", "endLine")
    if "entityKind" not in item and not any(
        k in item for k in ("ruleId", "evidenceSpanId", "entityRevision", *span_fields)
    ):
        if "memoryId" not in item:
            return ""
        return item["memoryId"] if valid_identifier(item["memoryId"]) else None
    if kind not in ("rule", "evidence_span") or "memoryId" in item:
        return None
    key, other = ("ruleId", "evidenceSpanId") if kind == "rule" else ("evidenceSpanId", "ruleId")
    identity, revision = item.get(key), item.get("entityRevision")
    prefix = "rule_" if kind == "rule" else "ev_"
    if other in item or not valid_identifier(identity, prefix):
        return None
    if not isinstance(revision, str) or not re.fullmatch(r"blake3:[0-9a-f]{64}", revision):
        return None
    detail = f"{identity} ({revision})"
    if kind == "rule" and any(k in item for k in span_fields):
        return None
    if kind == "evidence_span":
        session, start, end = item.get("sessionId"), item.get("startLine"), item.get("endLine")
        if not valid_identifier(session):
            return None
        if type(start) is not int or type(end) is not int or not 1 <= start <= end <= 2**32 - 1:
            return None
        detail += f" {session} L{start}-L{end}"
    return detail


def consume(response):
    if not isinstance(response, Mapping):
        return error_comment(MALFORMED_RESPONSE_CODE)
    if response.get("success") is not True:
        return error_comment(error_code(response))

    data = response.get("data")
    if not isinstance(data, Mapping):
        return error_comment(MALFORMED_RESPONSE_CODE)
    pack = data.get("pack")
    if not isinstance(pack, Mapping):
        return error_comment(MALFORMED_RESPONSE_CODE)

    text = pack.get("text")
    if text is not None and not isinstance(text, str):
        return error_comment(MALFORMED_RESPONSE_CODE)
    if text:
        return text

    budget = pack.get("budget", {})
    if not isinstance(pack.get("query", ""), str) or not isinstance(budget, Mapping):
        return error_comment(MALFORMED_RESPONSE_CODE)
    if any(type(n) is not int or n < 0 for n in (budget.get("usedTokens", 0), budget.get("maxTokens", 0))):
        return error_comment(MALFORMED_RESPONSE_CODE)
    items = pack.get("items", [])
    if not isinstance(items, list):
        return error_comment(MALFORMED_RESPONSE_CODE)
    lines = [
        f"# Context Pack: {pack.get('query', '')}\n\n",
        f"**Budget:** {budget.get('usedTokens', 0)}/{budget.get('maxTokens', 0)} tokens\n",
    ]
    for item in items:
        if not isinstance(item, Mapping):
            return error_comment(MALFORMED_RESPONSE_CODE)
        identity = item_identity(item)
        content = item.get("content", "")
        sources = item.get("provenance", [])
        why = item.get("why", "")
        rank = item.get("rank", 1)
        if (not isinstance(identity, str) or not isinstance(content, str)
                or type(rank) is not int or rank < 1 or not isinstance(item.get("section", ""), str)
                or not isinstance(why, str) or not isinstance(sources, list)):
            return error_comment(MALFORMED_RESPONSE_CODE)
        lines.append(
            f"\n## {item.get('section', 'memory')} {item.get('rank', '?')}. "
            f"{identity}\n\n"
        )
        # Keep embedded snippets inside the memory's Markdown fence.
        longest = max((len(run) for run in re.findall(r"`+", content)), default=0)
        fence = "`" * max(3, longest + 1)
        lines.append(f"{fence}\n{content}\n{fence}\n")
        if why:
            lines.append(f"\n**Why:** {why}\n")
        for source in sources:
            if not isinstance(source, Mapping) or not isinstance(source.get("uri", ""), str):
                return error_comment(MALFORMED_RESPONSE_CODE)
            if source.get("uri"):
                lines.append(f"\n**Source:** {source['uri']}\n")
    return "".join(lines)


def load_response(args):
    try:
        if args.from_stdin or not args.query:
            return json.load(sys.stdin)

        # A task can be called "replay" or start with a dash. Keep it out of
        # option parsing and keep child diagnostics out of the prompt stream.
        command = [args.ee, "pack", "--workspace", args.workspace, "--max-tokens",
                   str(args.max_tokens), "--json", "--", args.query]
        output = subprocess.check_output(command, text=True, timeout=900, stderr=subprocess.DEVNULL)
        return json.loads(output)
    except json.JSONDecodeError as e:
        print(f"Error decoding JSON response: {e}", file=sys.stderr)
        sys.exit(1)
    except subprocess.CalledProcessError as e:
        # The exception's default text includes the complete user query.
        print(f"ee pack exited with status {e.returncode}", file=sys.stderr)
        sys.exit(1)
    except subprocess.TimeoutExpired:
        print("ee pack timed out", file=sys.stderr)
        sys.exit(1)
    except (OSError, UnicodeError):
        print("Could not execute ee pack or read its response", file=sys.stderr)
        sys.exit(1)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--from-stdin", action="store_true")
    parser.add_argument("--workspace", default=".")
    parser.add_argument("--query")
    parser.add_argument("--max-tokens", type=int, default=1000)
    parser.add_argument("--ee", default="ee")
    args = parser.parse_args()
    print(consume(load_response(args)))


if __name__ == "__main__":
    main()
