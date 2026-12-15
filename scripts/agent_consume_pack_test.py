#!/usr/bin/env python3
"""Self-test for `agent_consume_pack.py` (bd-17c65.10.8 / J8).

Exercises the `consume()` function against representative ee response
shapes - both the post-A4 `pack.text` happy path and the items[]
fallback - plus error envelopes. The live round trip uses EE_BINARY
from verify.sh, or ee on PATH for a standalone run. Pass --static-only
to run just the binary-free contracts. Uses stdlib unittest.

Run:
    python3 scripts/agent_consume_pack_test.py
or via the standard unittest runner:
    python3 -m unittest scripts/agent_consume_pack_test.py
"""
import hashlib
import importlib.util
import io
import json
import os
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest import mock

_SPEC = importlib.util.spec_from_file_location(
    "agent_consume_pack",
    Path(__file__).resolve().parent / "agent_consume_pack.py",
)
assert _SPEC is not None and _SPEC.loader is not None
agent_consume_pack = importlib.util.module_from_spec(_SPEC)
_SPEC.loader.exec_module(agent_consume_pack)
consume = agent_consume_pack.consume


class ConsumeInstalledPack(unittest.TestCase):
    def selected_binary(self):
        # verify.sh supplies the digest of the exact binary it admitted.
        # Resolve once before changing directory or narrowing PATH.
        binary = shutil.which(os.environ.get("EE_BINARY") or "ee")
        self.assertIsNotNone(binary, "set EE_BINARY to the built CLI")
        path = Path(binary).resolve(strict=True)
        expected = os.environ.get("EE_BINARY_SHA256")
        if expected:
            digest = hashlib.sha256()
            with path.open("rb") as source:
                for chunk in iter(lambda: source.read(1024 * 1024), b""):
                    digest.update(chunk)
            self.assertEqual(digest.hexdigest(), expected, "EE_BINARY changed after verification")
        return str(path)

    def test_literal_task_delivers_the_saved_release_instruction(self):
        binary = self.selected_binary()
        consumer = str(Path(__file__).resolve().with_name("agent_consume_pack.py"))
        task = "--release"
        instruction = "Verify the signed DSR release manifest before publishing the CLI archive."
        with tempfile.TemporaryDirectory(prefix="ee-consumer-") as folder:
            root = Path(folder)
            workspace = root / "project"
            workspace.mkdir()
            env = {"PATH": os.defpath, "EE_EMBED_DOWNLOAD": "off", "NO_COLOR": "1"}
            for key in ("HOME", "USERPROFILE", "XDG_CONFIG_HOME", "XDG_DATA_HOME",
                        "XDG_STATE_HOME", "XDG_CACHE_HOME", "TMPDIR"):
                (root / key).mkdir()
                env[key] = str(root / key)
            for key in ("SYSTEMROOT", "WINDIR"):
                if key in os.environ:
                    env[key] = os.environ[key]

            def run(step, *argv):
                result = subprocess.run(argv, cwd=workspace, env=env, text=True,
                                        capture_output=True, timeout=60)
                self.assertEqual(result.returncode, 0, f"{step}: {result.stderr or result.stdout}")
                return result.stdout

            def ee(step, *args):
                output = run(step, binary, "--workspace", str(workspace), "--json", *args)
                try:
                    response = json.loads(output)
                except json.JSONDecodeError as error:
                    self.fail(f"{step} returned invalid JSON at offset {error.pos}")
                self.assertIs(response["success"], True, step)
                return response["data"]

            ee("initialize", "init")
            saved = ee("save release rule", "remember", instruction,
                       "--level", "procedural", "--kind", "rule")
            identity = saved["memory_id"]
            self.assertTrue(identity)
            receipt = ee("pack", "pack", "--max-tokens", "1000", "--", task)["pack"]
            self.assertIn(identity, [item.get("memoryId") for item in receipt["items"]])
            self.assertIn(instruction, receipt["text"])
            delivered = run("consume live pack", sys.executable, "-B", consumer, "--ee", binary,
                            "--workspace", str(workspace), f"--query={task}")
            self.assertIn(task, delivered)
            self.assertIn(identity, delivered)
            self.assertIn(instruction, delivered)
            self.assertNotIn(str(root), delivered)


class ConsumeHappyPath(unittest.TestCase):
    """Post-A4 happy path: when `pack.text` is present we use it verbatim."""

    def test_pack_text_is_used_verbatim_when_present(self) -> None:
        resp = {
            "schema": "ee.response.v2",
            "success": True,
            "data": {
                "pack": {
                    "text": "# Context Pack\n\nverbatim markdown body\n",
                    "items": [{"rank": 1, "content": "ignored when text present"}],
                }
            },
        }
        out = consume(resp)
        self.assertEqual(out, "# Context Pack\n\nverbatim markdown body\n")

    def test_empty_pack_text_falls_back_to_items_render(self) -> None:
        # An empty string is falsy, so consume() must drop through to the
        # items[] renderer so an agent never sees a zero-byte fragment.
        resp = {
            "schema": "ee.response.v2",
            "success": True,
            "data": {"pack": {"text": "", "query": "q", "items": []}},
        }
        out = consume(resp)
        self.assertIn("# Context Pack: q", out)


class ConsumeItemsFallback(unittest.TestCase):
    """Pre-A4 / no-text pack: render minimally from items[]."""

    def test_items_render_includes_header_budget_and_each_memory(self) -> None:
        resp = {
            "success": True,
            "data": {
                "pack": {
                    "query": "prepare release",
                    "budget": {"usedTokens": 750, "maxTokens": 1000},
                    "items": [
                        {
                            "rank": 1,
                            "memoryId": "mem_01abc",
                            "section": "procedural_rules",
                            "content": "Run cargo fmt --check.",
                            "why": "matched release query",
                        },
                        {
                            "rank": 2,
                            "memoryId": "mem_02def",
                            "section": "failures",
                            "content": "Release failed when index stale.",
                        },
                    ],
                }
            },
        }
        out = consume(resp)
        self.assertIn("# Context Pack: prepare release", out)
        self.assertIn("**Budget:** 750/1000 tokens", out)
        self.assertIn("## procedural_rules 1. mem_01abc", out)
        self.assertIn("Run cargo fmt --check.", out)
        self.assertIn("**Why:** matched release query", out)
        self.assertIn("## failures 2. mem_02def", out)
        # No `**Why:**` line when the item has no why field.
        why_lines = [ln for ln in out.splitlines() if ln.startswith("**Why:**")]
        self.assertEqual(
            len(why_lines), 1, f"expected exactly one Why line, got {why_lines!r}"
        )

    def test_items_render_handles_missing_fields_gracefully(self) -> None:
        # A degenerate pack with only the bare minimum still renders
        # without raising; the script must never throw on a schema
        # that ships fewer fields than the consumer expects.
        resp = {"success": True, "data": {"pack": {"items": [{"content": "x"}]}}}
        out = consume(resp)
        self.assertIn("# Context Pack:", out)
        self.assertIn("x", out)

    def test_items_render_includes_budget_block_with_default_zeros(self) -> None:
        # When `budget` is absent the renderer surfaces the default
        # `0/0 tokens` line. Agents can detect this as "no budget
        # reported" and avoid confusing it with the success case where
        # `usedTokens` happens to equal zero (rare but valid).
        resp = {
            "success": True,
            "data": {
                "pack": {"query": "q", "items": [{"rank": 1, "content": "x"}]}
            },
        }
        out = consume(resp)
        self.assertIn("**Budget:**", out)
        self.assertIn("0/0 tokens", out)

    def test_items_render_omits_why_block_when_field_empty(self) -> None:
        # `why: ""` (empty string) should not produce a `**Why:**` line.
        resp = {
            "success": True,
            "data": {
                "pack": {
                    "query": "q",
                    "items": [
                        {"rank": 1, "memoryId": "m1", "content": "x", "why": ""}
                    ],
                }
            },
        }
        out = consume(resp)
        self.assertNotIn("**Why:**", out)


class ConsumeNativeItems(unittest.TestCase):
    revision = "blake3:" + "a" * 64
    rule = dict(entityKind="rule", ruleId="rule_a", entityRevision=revision)
    span = dict(entityKind="evidence_span", evidenceSpanId="ev_b", entityRevision=revision,
                sessionId="ses_c", startLine=2, endLine=8)

    def render(self, *items):
        return consume({"success": True, "data": {"pack": {"items": list(items)}}})

    def test_native_items_keep_selection_identity_citations_and_fences(self):
        out = self.render(
            dict(self.rule, content="one\n```\ntwo", why="matched a rule"),
            dict(self.span, provenance=[{"uri": "cass://ses_c#L2-L8"}]),
        )
        self.assertLess(out.index("rule_a"), out.index("ev_b"))
        self.assertEqual(out.count(self.revision), 2)
        self.assertIn("ses_c L2-L8", out)
        self.assertIn("**Why:** matched a rule", out)
        self.assertIn("**Source:** cass://ses_c#L2-L8", out)
        self.assertIn("````\none\n```\ntwo\n````", out)

    def test_malformed_items_never_yield_partial_fragments(self):
        for item in (
            dict(self.rule, memoryId="mem_wrong"), dict(self.span, ruleId="rule_a"),
            dict(self.rule, ruleId="ev_a"), dict(self.rule, startLine=2),
            dict(self.rule, ruleId="rule_"), dict(self.rule, ruleId="rule_a\n## Next"),
            dict(self.span, evidenceSpanId="ev_"), dict(self.span, sessionId="sess_1\n"),
            {"memoryId": ""}, {"memoryId": "mem_1\nmore"},
            dict(self.span, entityRevision=""), dict(self.span, startLine=True),
            dict(self.span, endLine=1), dict(self.span, sessionId=""),
            dict(self.span, endLine=2**32), dict(self.rule, rank=True),
            dict(self.rule, section={"unexpected": "object"}),
            {"evidenceSpanId": "ev_b"}, {"entityKind": "unknown"},
            {"content": []}, {"provenance": [None]}, {"provenance": [{"uri": []}]},
        ):
            with self.subTest(item=item):
                self.assertEqual(self.render(self.rule, item), "<!-- ee error: malformed_pack_response -->")


class ConsumeErrorEnvelope(unittest.TestCase):
    """`success: false` responses produce an HTML comment, not silent empty."""

    def test_error_codes_cannot_end_the_comment_or_expose_arbitrary_fields(self):
        for code in ("bad -->\nextra content", "bad\ncode", ["private"], {"message": "private"}):
            with self.subTest(code=code):
                self.assertEqual(consume({"success": False, "error": {"code": code}}),
                                 "<!-- ee error: unknown -->")

    def test_error_envelope_renders_html_comment_with_code(self) -> None:
        resp = {
            "schema": "ee.error.v2",
            "success": False,
            "error": {"code": "search_index_stale", "message": "rebuild required"},
        }
        out = consume(resp)
        # The HTML-comment framing means a downstream Markdown renderer
        # silently swallows it; an agent that ignores comments still
        # sees zero noise, but an agent that inspects the raw fragment
        # can scrape the error code from it.
        self.assertIn("<!-- ee error:", out)
        self.assertIn("search_index_stale", out)
        self.assertTrue(out.startswith("<!--"))
        self.assertTrue(out.rstrip().endswith("-->"))

    def test_error_envelope_with_missing_error_object_uses_unknown(self) -> None:
        # An old/broken response that lacks the `error` field entirely
        # must not crash; the renderer falls back to the literal
        # "unknown" code so the agent can still distinguish error from
        # success.
        resp = {"success": False}
        out = consume(resp)
        self.assertIn("unknown", out)
        self.assertTrue(out.startswith("<!-- ee error:"))

    def test_missing_success_field_treated_as_error(self) -> None:
        # An old/broken response that lacks the `success` field must not
        # silently render an empty pack; it must produce the error
        # comment so the agent loop notices.
        resp = {"data": {"pack": {"text": "should not appear"}}}
        out = consume(resp)
        self.assertIn("<!-- ee error:", out)
        self.assertNotIn("should not appear", out)

    def test_non_object_response_fails_closed(self) -> None:
        out = consume(["not", "an", "envelope"])
        self.assertEqual(out, "<!-- ee error: malformed_pack_response -->")

    def test_success_without_data_pack_fails_closed(self) -> None:
        for resp in [
            {"success": True},
            {"success": True, "data": None},
            {"success": True, "data": {}},
            {"success": True, "data": {"pack": None}},
        ]:
            with self.subTest(resp=resp):
                out = consume(resp)
                self.assertEqual(out, "<!-- ee error: malformed_pack_response -->")

    def test_malformed_pack_text_fails_closed(self) -> None:
        for value in ({"not": "markdown"}, {}, [], False, 0):
            with self.subTest(text=value):
                resp = {"success": True, "data": {"pack": {"text": value}}}
                self.assertEqual(consume(resp), "<!-- ee error: malformed_pack_response -->")

    def test_malformed_items_fails_closed(self) -> None:
        for pack in [
            {"items": {"not": "a list"}},
            {"items": ["not an item object"]},
            {"budget": ["not", "an", "object"], "items": []},
            {"budget": {"usedTokens": True}},
            {"budget": {"maxTokens": -1}},
            {"query": ["not text"]},
        ]:
            with self.subTest(pack=pack):
                resp = {"success": True, "data": {"pack": pack}}
                out = consume(resp)
                self.assertEqual(out, "<!-- ee error: malformed_pack_response -->")


class LoadResponseCommand(unittest.TestCase):
    """Live command mode uses the canonical `ee pack` surface."""

    def test_load_response_invokes_canonical_pack_command(self) -> None:
        args = SimpleNamespace(
            from_stdin=False,
            query="prepare release",
            workspace=".",
            max_tokens=1000,
            ee="ee",
        )
        with mock.patch.object(
            agent_consume_pack.subprocess,
            "check_output",
            return_value=(
                '{"schema":"ee.response.v2","success":true,'
                '"data":{"pack":{"text":"# Pack\\n"}}}'
            ),
        ) as check_output:
            response = agent_consume_pack.load_response(args)

        self.assertEqual(response["data"]["pack"]["text"], "# Pack\n")
        command = check_output.call_args.args[0]
        self.assertEqual(command[:2], ["ee", "pack"])
        self.assertNotIn("context", command[:2])
        self.assertGreater(check_output.call_args.kwargs["timeout"], 0)
        self.assertIs(check_output.call_args.kwargs.get("stderr"), subprocess.DEVNULL)

    def test_option_and_subcommand_names_are_literal_queries(self):
        for query in ("replay", "--help", "-q", "two words"):
            args = SimpleNamespace(from_stdin=False, query=query, workspace=".",
                                   max_tokens=1000, ee="ee")
            with self.subTest(query=query), mock.patch.object(
                subprocess, "check_output", return_value="{}"
            ) as call:
                agent_consume_pack.load_response(args)
                self.assertEqual(call.call_args.args[0][-2:], ["--", query])

    def test_command_failures_never_echo_the_query(self) -> None:
        args = SimpleNamespace(from_stdin=False, query="private-task", workspace=".",
                               max_tokens=1000, ee="ee")
        argv = ["ee", "pack", args.query]
        for error in (subprocess.CalledProcessError(3, argv),
                      subprocess.TimeoutExpired(argv, 900), FileNotFoundError()):
            with self.subTest(error=type(error).__name__), mock.patch.object(
                subprocess, "check_output", side_effect=error
            ), mock.patch.object(sys, "stderr", new_callable=io.StringIO) as stderr:
                with self.assertRaises(SystemExit) as exit_status:
                    agent_consume_pack.load_response(args)
                self.assertEqual(exit_status.exception.code, 1)
                self.assertIn("ee pack", stderr.getvalue())
                self.assertNotIn(args.query, stderr.getvalue())


class ConsumePromptFragmentDiscipline(unittest.TestCase):
    """Output discipline checks that future agent harnesses can rely on."""

    def test_output_is_pure_markdown_no_tool_call_wrapping(self) -> None:
        # The whole point of J8: an agent prepends this verbatim to its
        # LLM prompt. No JSON envelopes, no XML tag wrappers, no "tool
        # result" framing; pure Markdown only.
        resp = {"success": True, "data": {"pack": {"text": "# Pack\n\nbody\n"}}}
        out = consume(resp)
        self.assertFalse(out.startswith("{"))
        self.assertFalse(out.startswith("<tool_result"))
        self.assertFalse(out.startswith("<response>"))

    def test_items_render_terminates_with_newline(self) -> None:
        # An agent concatenating this fragment with a subsequent prompt
        # block must not have to add a trailing newline. The items[]
        # fallback always ends with one (\n on the final code fence).
        resp = {
            "success": True,
            "data": {"pack": {"items": [{"content": "x"}]}},
        }
        out = consume(resp)
        self.assertTrue(out.endswith("\n"), f"items render must end \\n; got {out!r}")


if __name__ == "__main__":
    if "--static-only" in sys.argv:
        sys.argv.remove("--static-only")
        unittest.skip("live CLI round trip excluded by --static-only")(ConsumeInstalledPack)
    runner = unittest.main(exit=False, verbosity=2, module="__main__")
    sys.exit(0 if runner.result.wasSuccessful() else 1)
