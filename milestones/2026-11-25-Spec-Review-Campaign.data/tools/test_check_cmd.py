# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# cspell:ignore incognito
"""Tests for check_cmd.py (stdlib unittest; run with `python3 -I`).

    python3 -I milestones/2026-11-25-Spec-Review-Campaign.data/tools/test_check_cmd.py

Mocks: none. The checker is pure string/argv logic, so the tests call it
directly; the prompt-hash tests write real files in a temporary directory and
the CLI tests run the script as a subprocess.

The cases are the ones protocol Appendix A names (including the
``--prompt-file`` trap, where ``--pro`` is a substring of a flag every command
carries), plus the ways a command can sneak a weaker modality or a shared chat
past a sloppy parser.
"""

import hashlib
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import check_cmd as c  # noqa: E402

BASE = ("ah ask --deep-think --incognito --non-interactive --service chatgpt "
        "--browser-profile P1 --timeout 3600 --no-stream -v "
        "--prompt-file prompts/P.md --attach-file inputs/RQ/packed.md")


def without(cmd: str, token: str) -> str:
    assert token in cmd.split(), token
    return " ".join(t for t in cmd.split() if t != token)


class AppendixA(unittest.TestCase):
    def test_base_passes_with_either_alias(self) -> None:
        self.assertEqual(c.check(BASE), [])
        self.assertEqual(c.check(BASE.replace("--deep-think", "--pro")), [])

    def test_prompt_file_trap(self) -> None:
        # `--pro` is a substring of `--prompt-file`; with no deep-think flag the
        # command must fail, not pass.
        self.assertIn("--pro", "--prompt-file")  # the trap this test exists for
        bad = c.check(without(BASE, "--deep-think"))
        self.assertTrue(any("exactly one" in v for v in bad), bad)

    def test_forbidden_flags_each_fail(self) -> None:
        for flag in sorted(c.FORBIDDEN):
            self.assertTrue(c.check(BASE + " " + flag), flag)
        self.assertEqual(c.check(BASE + " --think"), ["forbidden --think"])
        self.assertIn("forbidden --continue-session", c.check(BASE + " --continue-session"))

    def test_both_modality_flags_fail(self) -> None:
        self.assertTrue(c.check(BASE + " --pro"))
        self.assertTrue(c.check(BASE + " --deep-think"))  # twice is ambiguous too

    def test_instant_and_deep_research_without_deep_think_fail(self) -> None:
        for flag in ("--instant", "--deep-research"):
            cmd = without(BASE, "--deep-think") + " " + flag
            bad = c.check(cmd)
            self.assertIn(f"forbidden {flag}", bad)
            self.assertTrue(any("exactly one" in v for v in bad))

    def test_incognito(self) -> None:
        self.assertIn("missing --incognito", c.check(without(BASE, "--incognito")))
        self.assertIn("--incognito must not be switched off",
                      c.check(BASE.replace("--incognito", "--incognito=no")))
        self.assertIn("--incognito must not be switched off",
                      c.check(BASE.replace("--incognito", "--incognito false")))
        self.assertEqual(c.check(BASE.replace("--incognito", "--incognito=true")), [])
        self.assertEqual(c.check(BASE.replace("--incognito", "--incognito=yes")), [])

    def test_non_interactive_required(self) -> None:
        self.assertEqual(c.check(without(BASE, "--non-interactive")),
                         ["missing --non-interactive"])

    def test_timeout(self) -> None:
        self.assertEqual(c.check(BASE.replace("3600", "120")), ["--timeout must be 3600"])
        self.assertEqual(c.check(BASE.replace("--timeout 3600", "--timeout=3600")), [])
        self.assertEqual(c.check(BASE.replace("--timeout 3600", "--timeout=120")),
                         ["--timeout must be 3600"])
        # no value: the next token is another flag
        self.assertIn("--timeout must be 3600", c.check(BASE.replace("--timeout 3600", "--timeout")))
        # no --timeout at all
        self.assertEqual(c.check(without(without(BASE, "3600"), "--timeout")),
                         ["missing --timeout"])
        # a second, conflicting --timeout is ambiguous
        self.assertIn("--timeout given more than once", c.check(BASE + " --timeout 120"))

    def test_service(self) -> None:
        self.assertEqual(c.check(BASE.replace("chatgpt", "gemini")), [])
        self.assertEqual(c.check(BASE.replace("chatgpt", "claude")),
                         ["--service must be chatgpt or gemini"])
        self.assertEqual(c.check(BASE.replace("--service chatgpt", "--service=gemini")), [])
        self.assertIn("missing --service", c.check(without(without(BASE, "chatgpt"), "--service")))


class TokenExactness(unittest.TestCase):
    def test_flag_text_inside_other_tokens_is_not_a_flag(self) -> None:
        # Paths and values that merely contain a forbidden flag's text.
        cmd = BASE + " --attach-file inputs/--all-notes.md --attach-file x--think.md"
        self.assertEqual(c.check(cmd), [])
        # ...and a modality flag hidden inside another token is not a modality flag.
        self.assertTrue(c.check(without(BASE, "--deep-think") + " --provider x"))

    def test_quoted_values_with_spaces_survive_shlex(self) -> None:
        cmd = BASE.replace("--browser-profile P1", "--browser-profile 'My Profile --think'")
        self.assertEqual(c.check(cmd), [])  # one token, not a flag
        self.assertEqual(c.check(["ah", "ask", "--deep-think", "--incognito", "--non-interactive",
                                  "--timeout", "3600", "--service", "gemini",
                                  "--browser-profile", "a b"]), [])

    def test_flag_in_value_position_still_fails_closed(self) -> None:
        self.assertIn("forbidden --instant", c.check(BASE + " --browser-profile --instant"))

    def test_value_on_boolean_modality_flag(self) -> None:
        self.assertIn("--deep-think takes no value", c.check(BASE.replace("--deep-think", "--deep-think=false")))

    def test_not_ah_ask(self) -> None:
        self.assertEqual(c.check("echo hi"), ["not an `ah ask` command"])
        self.assertEqual(c.check("ah task --deep-think"), ["not an `ah ask` command"])
        self.assertEqual(c.check(""), ["not an `ah ask` command"])
        self.assertEqual(c.check([]), ["not an `ah ask` command"])
        # a global flag before the subcommand is refused rather than guessed at
        self.assertEqual(c.check(BASE.replace("ah ask", "ah --api-base-url http://x ask")),
                         ["not an `ah ask` command"])

    def test_unbalanced_quote_is_a_violation_not_an_exception(self) -> None:
        bad = c.check("ah ask --deep-think 'oops")
        self.assertEqual(len(bad), 1)
        self.assertIn("cannot be split", bad[0])

    def test_double_dash_terminator_refused(self) -> None:
        self.assertEqual(c.check(BASE + " -- --think"), ["bare `--` hides later tokens from the check"])

    def test_list_and_string_agree(self) -> None:
        import shlex
        self.assertEqual(c.check(shlex.split(BASE)), c.check(BASE))


class PromptHash(unittest.TestCase):
    def test_prompt_hash(self) -> None:
        with tempfile.TemporaryDirectory() as d:
            (Path(d) / "prompts").mkdir()
            body = b"the fixed prompt\n"
            (Path(d) / "prompts/P.md").write_bytes(body)
            sha = hashlib.sha256(body).hexdigest()
            self.assertEqual(c.prompt_file_of(BASE), "prompts/P.md")
            self.assertEqual(c.check_prompt_sha256(BASE, sha, Path(d)), [])
            self.assertEqual(c.check_prompt_sha256(BASE, sha.upper(), Path(d)), [])
            bad = c.check_prompt_sha256(BASE, "0" * 64, Path(d))
            self.assertIn("differs", bad[0])
            self.assertIn("cannot read", c.check_prompt_sha256(BASE, sha, Path(d) / "nope")[0])
            no_prompt = BASE.replace("--prompt-file prompts/P.md", "")
            self.assertEqual(c.check_prompt_sha256(no_prompt, sha), ["no --prompt-file to hash"])


def log_row(**over: str) -> str:
    row = {"utc_start": "2026-11-27T09:00:00Z", "utc_end": "2026-11-27T09:20:00Z", "host": "h",
           "profile": "p", "service": "CG", "cell": "RQ-P-CG-r1", "attempt": "1",
           "block_order": "P,F,Z", "modality": "deep-think", "modality_observed": "Pro Extended",
           "driver": "electron", "ah_version": "0.6.17", "prompt_sha256": "a" * 64,
           "input_sha256": "b" * 64, "command": BASE, "args_check": "ok", "exit_code": "0",
           "answer_path": "answers/raw/RQ-P-CG-r1.md", "bytes": "1234", "status": "ok",
           "conversation_id": "-"}
    row.update(over)
    return "\t".join(row[k] for k in c.LOG_COLUMNS)


class SubmissionLog(unittest.TestCase):
    def test_good_line_header_blank_and_comment(self) -> None:
        self.assertEqual(c.check_log_line(log_row()), [])
        self.assertEqual(c.check_log_line("\t".join(c.LOG_COLUMNS)), [])
        self.assertEqual(c.check_log_line(""), [])
        self.assertEqual(c.check_log_line("# note"), [])
        gm = log_row(service="gemini", cell="RQ-P-GM-r1", command=BASE.replace("chatgpt", "gemini"))
        self.assertEqual(c.check_log_line(gm), [])

    def test_bad_command_in_log(self) -> None:
        bad = c.check_log_line(log_row(command=without(BASE, "--deep-think")))
        self.assertTrue(any("exactly one" in v for v in bad), bad)
        # and a log that claims args_check ok for it is flagged as such
        self.assertTrue(any("args_check says ok" in v for v in bad), bad)

    def test_args_check_must_match(self) -> None:
        self.assertTrue(any("passes" in v for v in c.check_log_line(log_row(args_check="fail"))))

    def test_modality_column(self) -> None:
        self.assertTrue(any("modality" in v for v in c.check_log_line(log_row(modality="think"))))
        # --pro is deep-think's alias, logged as deep-think
        self.assertEqual(c.check_log_line(log_row(command=BASE.replace("--deep-think", "--pro"))), [])

    def test_service_consistency(self) -> None:
        bad = c.check_log_line(log_row(service="GM"))
        self.assertTrue(any("does not match --service" in v for v in bad), bad)
        bad = c.check_log_line(log_row(cell="RQ-P-GM-r1"))
        self.assertTrue(any("names service" in v for v in bad), bad)
        # probes: PR-<what>-<service>
        self.assertEqual(c.check_log_line(log_row(cell="PR-Z-CG")), [])

    def test_status_forms(self) -> None:
        for ok in ("ok", "rejected:modality", "blocked:login", "failed:attachment-refused:13 files"):
            self.assertEqual(c.check_log_line(log_row(status=ok)), [], ok)
        for bad in ("done", "ok:", "failed", ""):
            self.assertTrue(c.check_log_line(log_row(status=bad)), bad)

    def test_wrong_column_count(self) -> None:
        self.assertIn("columns", c.check_log_line("a\tb")[0])

    def test_whole_log_reports_line_numbers(self) -> None:
        text = "\n".join(["\t".join(c.LOG_COLUMNS), log_row(),
                          log_row(command=BASE + " --instant", args_check="ok"), log_row()]) + "\n"
        got = c.check_log(text)
        self.assertEqual(list(got), [3])


class Cli(unittest.TestCase):
    def run_cli(self, *args: str) -> subprocess.CompletedProcess:
        return subprocess.run([sys.executable, "-I", str(HERE / "check_cmd.py"), *args],
                              capture_output=True, text=True)

    def test_string_and_argv_forms(self) -> None:
        r = self.run_cli(BASE)
        self.assertEqual((r.returncode, r.stdout.strip()), (0, "ok"))
        r = self.run_cli(*BASE.split())
        self.assertEqual(r.returncode, 0)
        r = self.run_cli(without(BASE, "--deep-think"))
        self.assertEqual(r.returncode, 1)
        self.assertIn("exactly one", r.stdout)

    def test_usage_and_log_mode(self) -> None:
        self.assertEqual(self.run_cli().returncode, 2)
        with tempfile.TemporaryDirectory() as d:
            p = Path(d) / "log.tsv"
            p.write_text("\t".join(c.LOG_COLUMNS) + "\n" + log_row() + "\n", encoding="utf-8")
            self.assertEqual(self.run_cli("--log", str(p)).returncode, 0)
            p.write_text(log_row(status="nope") + "\n", encoding="utf-8")
            r = self.run_cli("--log", str(p))
            self.assertEqual(r.returncode, 1)
            self.assertIn("line 1", r.stdout)
            self.assertEqual(self.run_cli("--log", str(Path(d) / "absent")).returncode, 2)


if __name__ == "__main__":
    unittest.main(verbosity=2)
