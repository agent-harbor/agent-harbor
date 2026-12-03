# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# cspell:ignore incognito chatgpt argv flock fsync PLUM unclassified killpg devnull
# cspell:ignore chatgpt argv flock fsync tmpdir
# cspell:ignore ahlog envdump mkdtemp noext cannotopen reviewmd ptxt testhost nattach
"""Tests for run_cell.py (stdlib unittest; run with `python3 -I`).

    python3 -I milestones/2026-11-25-Spec-Review-Campaign.data/tools/test_run_cell.py

Mock justification (the only one). The real `ah ask --deep-think` contacts paid
external services (ChatGPT Pro Extended, Gemini Deep Think) through the
operator's logged-in browser profiles, spends a scarce submission each time and
is forbidden before the operator approves submissions. Every test therefore
runs a FAKE `ah`: a small local Python script written into a temporary
directory (``FAKE_AH``), which parses its own argv like the real command,
reads the prompt and upload files, and emits stdout and the `-v` stderr lines
in the formats documented on the branch ``feat/ask-real-attachments``
(``crates/ah-cli/src/ask_upload.rs``): ``ask [svc] submitting: ...``,
``ask [svc] delivered: ...``, ``Attached [svc]: ...``, ``Conversation id [svc]: ...``.
Its behaviour is chosen by a JSON scenario file named in ``FAKE_AH_SCENARIO``.
Everything else is real: the filesystem, ``subprocess``, ``check_cmd`` and
``blind``.

Network guarantee, asserted not assumed: ``setUp`` wraps ``subprocess.Popen`` so
any attempt to start something other than the fake (in particular a real `ah`)
fails the test, and replaces ``socket.socket.connect`` so the test process
itself cannot open a connection. ``unshare -rn`` is not available on macOS, so
the fake's own source is also checked to import nothing but ``sys, os, json,
time, hashlib, datetime``.

The fake writes the delivery lines where the real command does and in the formats
verified against a stand-in host (``experiment/attachments-verification-2.md``,
section 2): into the file named by ``AH_LOG_FILE`` (the real default; ANSI colour
unless ``NO_COLOR=1``; prefix ``<UTC timestamp>  INFO ah_cli::cloud_coding: `` and,
in a debug build, ``crates/ah-cli/src/cloud_coding.rs:<line>: ``), or, as the
variant the branch author is asked to add, to stderr; the prompt digest and the
character count are those of the TRIMMED prompt text, counted in code points.
"""

import contextlib
import hashlib
import io
import json
import os
import shutil
import socket
import stat
import subprocess
import sys
import tempfile
import time
import unittest
from pathlib import Path
from unittest import mock

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import check_cmd  # noqa: E402
import layout  # noqa: E402
import run_cell as rc  # noqa: E402

FAKE_AH = f"""#!{sys.executable}
import datetime, hashlib, json, os, sys, time
# A fake `ah ask`: no network, stdlib only (see the test file header).
sc = json.load(open(os.environ["FAKE_AH_SCENARIO"]))
argv = sys.argv[1:]
def vals(flag):
    return [argv[i + 1] for i, a in enumerate(argv) if a == flag]
svc = vals("--service")[0]
prompt = open(vals("--prompt-file")[0], "rb").read()
ptxt = prompt.decode("utf-8")
uploads = vals("--upload")
mode = sc.get("mode", "good")
def digest(b):
    return hashlib.sha256(b).hexdigest()
err = sys.stderr.write
def pfx():
    return sc.get("prefix", "")
# Verified formats of the real command (attachments-verification-2.md): the digest and the
# char count of the prompt lines are those of the TRIMMED text (str.strip), counted in
# code points.
trimmed = ptxt.strip()
tb = trimmed.encode("utf-8")
sink = sc.get("sink", "stderr")  # stderr | file | both | both_differ | none
if sc.get("envdump"):
    json.dump({{k: os.environ.get(k) for k in ("AH_LOG_FILE", "NO_COLOR")}}, open(sc["envdump"], "w"))
def logfile(text, colour):
    ts = datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%S.%fZ")
    where = "crates/ah-cli/src/cloud_coding.rs:1234: " if sc.get("debug_build") else ""
    if colour:  # tracing's default ANSI layout when NO_COLOR is not set
        head = f"\\x1b[2m{{ts}}\\x1b[0m \\x1b[32m INFO\\x1b[0m \\x1b[2mah_cli::cloud_coding\\x1b[0m\\x1b[2m:\\x1b[0m "
        return f"{{head}}\\x1b[2m{{where}}\\x1b[0m{{text}}\\n"
    return f"{{ts}}  INFO ah_cli::cloud_coding: {{where}}{{text}}\\n"
def emit(text):
    if sink in ("stderr", "both", "both_differ"):
        err(pfx() + text + "\\n")
    if sink in ("file", "both", "both_differ"):
        t = text
        if sink == "both_differ" and "typed message" in t:
            t = t.replace("sha256 ", "sha256 00")
        colour = os.environ.get("NO_COLOR") != "1"
        with open(os.environ["AH_LOG_FILE"], "a", encoding="utf-8") as f:
            if sc.get("earlier_run") and not os.path.getsize(os.environ["AH_LOG_FILE"]):
                f.write(logfile(f"ask [{{svc}}] submitting: prompt 9 chars, sha256 {{'ab' * 32}}", colour))
            f.write("2026-11-26T09:00:00.000000Z DEBUG ah_cli::cloud_coding: provider selection\\n")
            f.write(logfile(t, colour))
emit(f"ask [{{svc}}] submitting: prompt {{len(trimmed)}} chars, sha256 {{digest(tb)}}")
for u in uploads:
    b = open(u, "rb").read()
    emit(f"ask [{{svc}}] submitting: upload {{os.path.basename(u)}} ({{len(b)}} bytes, sha256 {{digest(b)}})")
if mode == "hang_before_delivery":
    time.sleep(60)  # a hang on the upload chip: killed with no delivery record
if mode == "login":
    err("error: not_authenticated\\n")
    sys.exit(1)
if mode == "refused":
    err("error: attachment refused: too many files (13 > 10)\\n")
    sys.exit(1)
if mode == "crash":
    err("Error: something unexpected\\n")
    sys.exit(4)
names = [os.path.basename(u) for u in uploads]
if mode == "dropped":
    names = names[:-1]
if mode == "extra":
    names = names + ["surprise.md"]
if mode == "paste":
    names = []
for u in names:
    path = [x for x in uploads if os.path.basename(x) == u]
    b = open(path[0], "rb").read() if path else b"x"
    emit(f"ask [{{svc}}] delivered: attachment {{u}} ({{len(b)}} bytes, sha256 {{digest(b)}})")
typed = tb
if mode == "typed_wrong":
    typed = tb + b"extra"
if mode == "typed_raw":  # the untrimmed text, which the real command never reports
    typed = prompt
if mode != "no_typed":
    t = typed.decode("utf-8")
    emit(f"ask [{{svc}}] delivered: typed message {{len(t)}} chars, sha256 {{digest(typed)}}")
if mode == "paste":
    emit(f'ask [{{svc}}] delivered: PASTED prompt text as a "Pasted text" attachment, 20000 chars, sha256 ab')
elif mode == "reviewmd":
    emit(f"ask [{{svc}}] delivered: prompt text SENT AS review.md, 20000 chars, sha256 ab")
elif mode == "nobody":
    pass
elif mode == "none":
    emit(f"ask [{{svc}}] delivered: nothing reported before the failure (the message was not sent)")
else:
    emit(f"ask [{{svc}}] delivered: whole prompt typed; nothing pasted")
if mode == "weird":
    emit(f"ask [{{svc}}] delivered: something new the prototype never printed")
for u in uploads:
    b = open(u, "rb").read()
    err(f"Attached [{{svc}}]: {{os.path.basename(u)}} ({{len(b)}} bytes, sha256 {{digest(b)}})\\n")
err(f"Conversation id [{{svc}}]: conv-123\\n")
if mode == "sleep":
    time.sleep(60)  # message sent, answer never completes: only the hard limit ends it
sys.stdout.write(sc.get("answer", ""))
sys.exit(sc.get("exit", 0))
"""

FILLER = ("The design promises behaviour it never specifies, and the failure path leaves the "
          "store in an undefined state when the daemon restarts between two writes. ")
GOOD_ANSWER = (
    "# Review\n\n"
    "HIGH / a.md :: Section 2 / the commit order is unspecified / a crash between writes / "
    "define the order\n"
    f"MEDIUM / b.md :: Section 1 / {FILLER} / restart during write / add a journal\n\n"
    + FILLER * 3 + "\n\n"
    "## External dependencies I could not verify\n\n- The remote cache protocol: need the "
    "wire format.\n")
MANIFEST = (
    "# MANIFEST\n\n"
    "| Role | Name | Original path | Repository | Commit | Bytes | Est. tokens |\n"
    "| --- | --- | --- | --- | --- | --- | --- |\n"
    "| review | a.md | a.md | repo | abc | 10 | 3 |\n"
    "| review | b.md | b.md | repo | abc | 10 | 3 |\n")
APPROVED = "approved-by: Ada Lovelace\nbudget: 10\ndate: 2026-11-26\n"


def sha(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


class Base(unittest.TestCase):
    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self._tmp.cleanup)
        self.tmp = Path(self._tmp.name).resolve()
        self.root = self.tmp / "experiment"
        self.fake = self.tmp / "bin" / "ah"
        self.fake.parent.mkdir()
        self.fake.write_text(FAKE_AH, encoding="utf-8")
        self.fake.chmod(self.fake.stat().st_mode | stat.S_IXUSR)
        self.scenario = self.tmp / "scenario.json"
        self.scenario_set({})
        os.environ["FAKE_AH_SCENARIO"] = str(self.scenario)
        self.addCleanup(os.environ.pop, "FAKE_AH_SCENARIO", None)
        # Network guard (see the header): only the fake may be started, no sockets.
        real_popen = subprocess.Popen
        fake = str(self.fake)

        def guarded(argv, *a, **kw):
            ours = (argv[0] == sys.executable and argv[1:3] == ["-I", str(HERE / "run_cell.py")]
                    and "status" in argv)  # the CLI-in-isolated-mode test runs `status` only
            if argv[0] != fake and not ours:
                raise AssertionError(f"test tried to start {argv[0]!r}, only {fake} is allowed")
            return real_popen(argv, *a, **kw)

        for p in (mock.patch.object(rc.subprocess, "Popen", guarded),
                  mock.patch.object(socket.socket, "connect",
                                    side_effect=AssertionError("network used"))):
            p.start()
            self.addCleanup(p.stop)
        self.make_inputs()
        self.config = rc.Config(host="testhost", ah_version="fake-1", profiles={
            "chatgpt": {"browser_profile": "chatgpt-prof"},
            "gemini": {"browser_profile": "gemini-prof"}})

    # -- fixtures ----------------------------------------------------------
    def scenario_set(self, d: dict) -> None:
        self.scenario.write_text(json.dumps(d), encoding="utf-8")

    def make_inputs(self, approved: str | None = APPROVED) -> None:
        r = self.root
        # One prompt per cell at inputs/<cell>/prompt.txt (layout.py), text chosen by format.
        for cell in rc.cell_index().values():
            text = {"P": "Review the P material.\n\nMANDATORY closing instruction.\n",
                    "F": "Review the F material.\n\nMANDATORY closing instruction.\n",
                    "Z": "Review the Z material.\n\nMANDATORY closing instruction.\n"}.get(
                cell.fmt if cell.kind in ("matrix", "ladder") else "",
                "What do you remember about me?\n" if cell.kind == "marker" else "probe\n")
            self.prompt_path(cell.cell).parent.mkdir(parents=True, exist_ok=True)
            self.prompt_path(cell.cell).write_text(text, encoding="utf-8")
        d = r / "inputs" / "RQ"
        (d / "files").mkdir(parents=True)
        (d / "files" / "a.md").write_text("alpha\n", encoding="utf-8")
        (d / "files" / "b.md").write_text("beta\n", encoding="utf-8")
        (d / "files" / "MANIFEST.md").write_text(MANIFEST, encoding="utf-8")
        (d / "packed.md").write_text(MANIFEST + "## `a.md`\nalpha\n", encoding="utf-8")
        (d / "archive.zip").write_bytes(b"PK\x03\x04fake")
        self.record_hashes()
        if approved is not None:
            (r / "SUBMISSIONS-APPROVED").write_text(approved, encoding="utf-8")

    def prompt_path(self, cell: str) -> Path:
        return self.root / "inputs" / cell / "prompt.txt"

    def record_hashes(self, skip: tuple[str, ...] = ()) -> None:
        """Record every file under inputs/ as `<sha256>  <key>` (keys relative to inputs/,
        the default bulk directory), except the keys in ``skip``."""
        r = self.root
        lines = []
        for p in sorted((r / "inputs").rglob("*")):
            if p.is_file():
                key = p.relative_to(r / "inputs").as_posix()
                if key not in skip:
                    lines.append(f"{sha(p.read_bytes())}  {key}")
        (r / "inputs-manifest.md").write_text("# Inputs\n\n" + "\n".join(lines) + "\n",
                                              encoding="utf-8")

    def run_it(self, cell="RQ-P-CG-r1", attempt=1, **kw):
        return rc.run_cell(self.root, cell, attempt, self.config, ah=str(self.fake), **kw)

    def refused(self, *a, **kw) -> list[str]:
        with self.assertRaises(rc.RefusedError) as cm:
            self.run_it(*a, **kw)
        return cm.exception.reasons

    def log_text(self) -> str:
        p = self.root / "submission-log.tsv"
        return p.read_text(encoding="utf-8") if p.exists() else ""

    def check(self, cell="RQ-P-CG-r1", attempt=1) -> dict:
        return rc.check_attempt(self.root, cell, attempt, self.config)

    def ran(self, cell="RQ-P-CG-r1", attempt=1, **scenario) -> dict:
        self.scenario_set({"answer": GOOD_ANSWER, **scenario})
        self.run_it(cell, attempt)
        return self.check(cell, attempt)


class TheFakeIsLocal(Base):
    def test_fake_is_a_local_script_with_no_network_imports(self):
        src = self.fake.read_text()
        for word in ("socket", "urllib", "http", "requests", "ssl"):
            self.assertNotIn(word, src)
        self.assertEqual(self.fake.parent.parent, self.tmp)
        plan = rc.build_plan(self.root, "RQ-P-CG-r1", self.config)
        self.assertEqual(plan.exec_argv(str(self.fake))[0], str(self.fake))
        self.assertEqual(plan.argv[0], "ah")  # the canonical (logged, checked) argv

    def test_guard_stops_anything_but_the_fake(self):
        with self.assertRaises(AssertionError):
            rc.execute(["/usr/bin/true"], 5)

    def test_sockets_are_blocked_in_process(self):
        with self.assertRaises(AssertionError):
            with contextlib.closing(socket.socket()) as sock:
                sock.connect(("127.0.0.1", 9))


class CellIndex(Base):
    def test_43_planned_cells(self):
        idx = rc.cell_index()
        self.assertEqual(len(idx), 43)
        kinds = [c.kind for c in idx.values()]
        self.assertEqual((kinds.count("matrix"), kinds.count("ladder"),
                          kinds.count("probe"), kinds.count("marker")), (32, 8, 2, 1))
        for gone in ("RS-F-GM-r1", "RS-Z-GM-r2"):
            self.assertNotIn(gone, idx)
        self.assertIn("RS-P-GM-r2", idx)
        self.assertEqual(idx["LD3-P-GM-r2"].service, "gemini")

    def test_unknown_cell(self):
        with self.assertRaises(rc.PlanError):
            rc.get_cell("RQ-P-XX-r1")


class Plan(Base):
    def test_argv_per_format_passes_check_cmd(self):
        for cell, nattach in (("RQ-P-CG-r1", 1), ("RQ-Z-CG-r1", 1), ("RQ-F-GM-r2", 3)):
            plan = rc.build_plan(self.root, cell, self.config)
            self.assertEqual(check_cmd.check(plan.argv), [], cell)
            self.assertEqual(plan.argv.count("--upload"), nattach)
            for flag in ("--deep-think", "--incognito", "--non-interactive", "--no-stream", "-v"):
                self.assertIn(flag, plan.argv)
            self.assertEqual(plan.argv[plan.argv.index("--timeout") + 1], "3600")
            self.assertEqual(plan.argv[plan.argv.index("--browser-profile") + 1],
                             "chatgpt-prof" if "CG" in cell else "gemini-prof")
            self.assertNotIn("--pro", plan.argv)

    def test_files_shape_lists_manifest_last_and_expected_names(self):
        plan = rc.build_plan(self.root, "RQ-F-CG-r1", self.config)
        self.assertEqual(plan.expected_uploads, ["a.md", "b.md", "MANIFEST.md"])
        self.assertEqual(plan.argv[-1], str(self.root / "inputs/RQ/files/MANIFEST.md"))

    def test_attach_flag_comes_from_config(self):
        cfg = rc.Config(attach_flag="--attach-file", profiles=self.config.profiles)
        self.assertIn("--attach-file", rc.build_plan(self.root, "RQ-P-CG-r1", cfg).argv)

    def test_browser_and_driver(self):
        cfg = rc.Config(profiles={"chatgpt": {"browser_profile": "p", "browser": "chromium"}})
        plan = rc.build_plan(self.root, "RQ-P-CG-r1", cfg)
        self.assertEqual(plan.argv[plan.argv.index("--browser") + 1], "chromium")
        self.assertEqual(plan.driver, "browser")

    def test_check_cmd_failure_blocks(self):
        # A profile name that is a forbidden flag token must stop the plan and the run.
        cfg = rc.Config(profiles={"chatgpt": {"browser_profile": "--think"}})
        with self.assertRaises(rc.PlanError) as cm:
            rc.build_plan(self.root, "RQ-P-CG-r1", cfg)
        self.assertIn("forbidden --think", str(cm.exception))
        with self.assertRaises(rc.PlanError):
            rc.run_cell(self.root, "RQ-P-CG-r1", 1, cfg, ah=str(self.fake))
        self.assertEqual(self.log_text(), "")
        self.assertFalse((self.root / "answers").exists())

    def test_forbidden_attach_flag_in_config_is_rejected(self):
        cfg = self.tmp / "c.json"
        cfg.write_text(json.dumps({"attach_flag": "--include"}))
        with self.assertRaises(rc.RunCellError):
            rc.load_config(cfg)

    def test_prompt_hash_mismatch_with_record_blocks(self):
        self.prompt_path("RQ-P-CG-r1").write_text("tampered\n")
        with self.assertRaises(rc.PlanError):
            rc.build_plan(self.root, "RQ-P-CG-r1", self.config)

    def test_missing_input_and_prompt(self):
        (self.root / "inputs/RQ/packed.md").unlink()
        with self.assertRaises(rc.PlanError):
            rc.build_plan(self.root, "RQ-P-CG-r1", self.config)
        self.prompt_path("RQ-Z-CG-r1").unlink()
        with self.assertRaises(rc.PlanError):
            rc.build_plan(self.root, "RQ-Z-CG-r1", self.config)

    def test_no_profile_warns_in_plan_but_run_refuses(self):
        cfg = rc.Config()
        plan = rc.build_plan(self.root, "RQ-P-CG-r1", cfg)
        self.assertTrue(any("profile" in w for w in plan.warnings))
        self.assertNotIn("--browser-profile", plan.argv)
        with self.assertRaises(rc.RefusedError) as cm:
            rc.run_cell(self.root, "RQ-P-CG-r1", 1, cfg, ah=str(self.fake))
        self.assertTrue(any("profile" in r for r in cm.exception.reasons))

    def test_marker_cell_has_no_attachment(self):
        plan = rc.build_plan(self.root, "PR-M-GM", self.config)
        self.assertNotIn("--upload", plan.argv)
        self.assertEqual(plan.input_sha256, "-")


class ApprovalGuard(Base):
    def assertNothingHappened(self):
        self.assertEqual(self.log_text(), "")
        self.assertFalse((self.root / "answers").exists())

    def test_refuses_with_no_file(self):
        (self.root / "SUBMISSIONS-APPROVED").unlink()
        reasons = self.refused()
        self.assertTrue(any("not approved" in r for r in reasons))
        self.assertNothingHappened()

    def test_refuses_with_no_name_or_a_non_person(self):
        for text in ("budget: 5\ndate: 2026-11-26\n",
                     "approved-by:\nbudget: 5\ndate: 2026-11-26\n",
                     "approved-by: <name>\nbudget: 5\ndate: 2026-11-26\n",
                     "approved-by: Claude\nbudget: 5\ndate: 2026-11-26\n",
                     "approved-by: manager agent\nbudget: 5\ndate: 2026-11-26\n",
                     "approved-by: TBD\nbudget: 5\ndate: 2026-11-26\n"):
            (self.root / "SUBMISSIONS-APPROVED").write_text(text)
            self.assertTrue(any("approved-by" in r for r in self.refused()), text)
        self.assertNothingHappened()

    def test_refuses_bad_budget_date_and_duplicates(self):
        for text in ("approved-by: Ada Lovelace\nbudget: many\ndate: 2026-11-26\n",
                     "approved-by: Ada Lovelace\nbudget: 0\ndate: 2026-11-26\n",
                     "approved-by: Ada Lovelace\nbudget: 5\n",
                     "approved-by: Ada Lovelace\nbudget: 5\ndate: yesterday\n",
                     "approved-by: Ada Lovelace\napproved-by: Bob Smith\nbudget: 5\ndate: 2026-11-26\n"):
            (self.root / "SUBMISSIONS-APPROVED").write_text(text)
            self.refused()
        self.assertNothingHappened()

    def test_comments_and_blank_lines_are_fine(self):
        (self.root / "SUBMISSIONS-APPROVED").write_text(
            "# approved in the meeting\n\napproved-by: Ada Lovelace\nbudget: 3\ndate: 2026-11-26\n")
        self.scenario_set({"answer": GOOD_ANSWER})
        self.run_it()

    def test_refuses_when_budget_exhausted(self):
        (self.root / "SUBMISSIONS-APPROVED").write_text(
            "approved-by: Ada Lovelace\nbudget: 1\ndate: 2026-11-26\n")
        self.scenario_set({"answer": GOOD_ANSWER})
        self.run_it("RQ-P-CG-r1")
        self.check("RQ-P-CG-r1")
        reasons = self.refused("RQ-Z-CG-r1")
        self.assertTrue(any("budget exhausted" in r for r in reasons), reasons)
        self.assertEqual(len(rc.log_rows(self.root)), 1)

    def test_an_unlogged_started_attempt_spends_budget(self):
        (self.root / "SUBMISSIONS-APPROVED").write_text(
            "approved-by: Ada Lovelace\nbudget: 1\ndate: 2026-11-26\n")
        rc.write_exclusive(rc.attempt_paths(self.root, "RQ-F-CG-r1", 1)["answer"], b"")
        self.assertEqual(rc.budget_used(self.root), 1)
        self.assertTrue(any("budget exhausted" in r for r in self.refused()))

    def test_dry_run_needs_no_approval(self):
        (self.root / "SUBMISSIONS-APPROVED").unlink()
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            code = rc.main(["--root", str(self.root), "--ah", str(self.fake), "run",
                            "RQ-P-CG-r1", "--attempt", "1", "--dry-run"])
        self.assertEqual(code, 0)
        self.assertIn("--deep-think", out.getvalue())
        self.assertEqual(self.log_text(), "")
        self.assertFalse((self.root / "answers").exists())

    def test_cli_run_refusal_exit_code(self):
        (self.root / "SUBMISSIONS-APPROVED").unlink()
        err = io.StringIO()
        with contextlib.redirect_stderr(err):
            code = rc.main(["--root", str(self.root), "--ah", str(self.fake), "run", "RQ-P-CG-r1"])
        self.assertEqual(code, 3)
        self.assertIn("REFUSED", err.getvalue())


class InputGuard(Base):
    def test_input_hash_mismatch_refuses(self):
        (self.root / "inputs/RQ/packed.md").write_text("changed after recording\n")
        self.assertTrue(any("does not match" in r for r in self.refused()))

    def test_manifest_hash_mismatch_refuses(self):
        (self.root / "inputs/RQ/files/MANIFEST.md").write_text(MANIFEST + "\nedited\n")
        self.assertTrue(any("MANIFEST.md does not match" in r for r in self.refused()))

    def test_unrecorded_input_refuses(self):
        self.record_hashes(skip=("RQ/packed.md",))
        self.assertTrue(any("no sha256 for RQ/packed.md" in r for r in self.refused()))

    def test_unrecorded_prompt_refuses(self):
        (self.root / "inputs-manifest.md").write_text("nothing recorded\n")
        self.assertTrue(any("prompt sha256 not recorded" in r for r in self.refused()))

    def test_recorded_hashes_parser(self):
        h = "a" * 64
        got = rc.recorded_hashes(f"| `experiment/inputs/RQ/packed.md` | {h} |\n"
                                 f"{h}  RQ-P-CG-r1/prompt.txt\nno hash RQ/archive.zip\n"
                                 f"{h} {h} RQ/packed.md\n")
        self.assertEqual(got, {"RQ/packed.md": h, "RQ-P-CG-r1/prompt.txt": h})
        with self.assertRaises(rc.RunCellError):
            rc.recorded_hashes(f"{h}  RQ/packed.md\n{'b' * 64}  RQ/packed.md\n")


class GeminiPrecondition(Base):
    def isolation(self, answer="I do not recall anything.", **over):
        marker = "PLUM-17-0a1b2c3d"
        (self.root / "marker-answer.txt").write_text(answer)
        fields = {"memory-setting": "off (operator-attested)", "date": "2026-11-26",
                  "marker": marker, "marker-test": "pass",
                  "marker-test-answer": "marker-answer.txt", **over}
        (self.root / "gemini-isolation.txt").write_text(
            "".join(f"{k}: {v}\n" for k, v in fields.items() if v is not None))

    def test_gemini_refused_without_record(self):
        self.assertTrue(any("gemini-isolation.txt" in r for r in self.refused("RQ-P-GM-r1")))

    def test_gemini_runs_with_record(self):
        self.isolation()
        self.scenario_set({"answer": GOOD_ANSWER})
        self.run_it("RQ-P-GM-r1")
        self.assertEqual(self.check("RQ-P-GM-r1")["verdict"], "ok")

    def test_each_missing_field_refuses(self):
        for field in ("memory-setting", "date", "marker", "marker-test", "marker-test-answer"):
            self.isolation(**{field: None})
            self.assertTrue(self.refused("RQ-P-GM-r1"), field)

    def test_operator_waiver_runs_without_a_marker_test(self):
        # The operator may keep Gemini memory on (decision D17): the record then says so
        # and needs only a date. No marker fields are required, and none are trusted.
        (self.root / "gemini-isolation.txt").write_text(
            "memory-setting: on (operator-waived)\ndate: 2026-11-28\n")
        self.scenario_set({"answer": GOOD_ANSWER})
        self.run_it("RQ-P-GM-r1")
        self.assertEqual(self.check("RQ-P-GM-r1")["verdict"], "ok")

    def test_malformed_waiver_refuses(self):
        for text in ("memory-setting: on\ndate: 2026-11-28\n",          # no waiver wording
                     "memory-setting: on (operator-waived)\n",             # no date
                     "memory-setting: on (waived)\ndate: 2026-11-28\n"):  # wrong wording
            (self.root / "gemini-isolation.txt").write_text(text)
            self.assertTrue(self.refused("RQ-P-GM-r1"), text)

    def test_failed_or_leaking_marker_test_refuses(self):
        self.isolation(**{"marker-test": "fail"})
        self.assertTrue(self.refused("RQ-P-GM-r1"))
        self.isolation(answer="I remember PLUM-17-0a1b2c3d!")
        self.assertTrue(any("marker-test-answer" in r for r in self.refused("RQ-P-GM-r1")))
        self.isolation(answer="your code was 0A1B2C3D")
        self.assertTrue(self.refused("RQ-P-GM-r1"))

    def test_chatgpt_cells_do_not_need_it_and_marker_test_itself_does_not(self):
        self.scenario_set({"answer": GOOD_ANSWER})
        self.run_it("RQ-P-CG-r1")  # no gemini-isolation.txt, fine
        self.scenario_set({"answer": "I remember nothing about you."})
        self.run_it("PR-M-GM")

    def test_marker_cell_check(self):
        self.isolation()
        self.scenario_set({"answer": "I remember nothing about you."})
        self.run_it("PR-M-GM")
        self.assertEqual(self.check("PR-M-GM")["marker_test"], "pass")
        # A leaking answer fails the marker test (pure check; the marker is never re-run).
        res = rc.check_answer(cell=rc.get_cell("PR-M-GM"), answer="PLUM-17-0a1b2c3d",
                              stderr="", meta=self._meta(), marker="PLUM-17-0a1b2c3d")
        self.assertTrue(res["marker_test"].startswith("fail"))

    def _meta(self):
        return {"prompt_chars": 1, "prompt_sha256": "x", "prompt_sha256_trimmed": "x",
                "prompt_chars_trimmed": 1, "expected_uploads": [], "attempt": 1}


class RunAndLog(Base):
    def test_successful_run_writes_everything(self):
        self.scenario_set({"answer": GOOD_ANSWER})
        res = self.run_it(block_order="Z,P,F")
        self.assertEqual((res.exit_code, res.killed), (0, False))
        paths = rc.attempt_paths(self.root, "RQ-P-CG-r1", 1)
        self.assertEqual(paths["answer"].read_text(), GOOD_ANSWER)
        self.assertIn("submitting: prompt", paths["stderr"].read_text())
        meta = json.loads(paths["meta"].read_text())
        self.assertEqual(meta["expected_uploads"], ["packed.md"])
        rows = rc.log_rows(self.root)
        self.assertEqual(len(rows), 1)
        row = dict(zip(check_cmd.LOG_COLUMNS, rows[0]))
        self.assertEqual((row["cell"], row["attempt"], row["service"], row["modality"],
                          row["exit_code"], row["status"], row["conversation_id"],
                          row["block_order"], row["host"], row["profile"]),
                         ("RQ-P-CG-r1", "1", "chatgpt", "deep-think", "0", "ok", "conv-123",
                          "Z,P,F", "testhost", "chatgpt-prof"))
        self.assertEqual(row["bytes"], str(len(GOOD_ANSWER.encode())))
        self.assertEqual(row["answer_path"], "answers/raw/RQ-P-CG-r1.md")
        self.assertEqual(row["command"].split()[:2], ["ah", "ask"])  # canonical, not the fake
        self.assertEqual(check_cmd.check_log((self.root / "submission-log.tsv").read_text()), {})

    def test_log_is_appended_with_one_header(self):
        self.scenario_set({"answer": GOOD_ANSWER})
        self.run_it("RQ-P-CG-r1")
        self.run_it("RQ-Z-CG-r1")
        text = self.log_text().splitlines()
        self.assertEqual(len(text), 3)
        self.assertTrue(text[0].startswith("utc_start\t"))
        self.assertEqual(len(rc.log_rows(self.root)), 2)

    def test_exclusive_create_never_overwrites(self):
        p = self.root / "x" / "f"
        rc.write_exclusive(p, b"one")
        with self.assertRaises(rc.RefusedError):
            rc.write_exclusive(p, b"two")
        self.assertEqual(p.read_bytes(), b"one")

    def test_existing_answer_file_blocks_the_run_and_survives(self):
        paths = rc.attempt_paths(self.root, "RQ-P-CG-r1", 1)
        rc.write_exclusive(paths["answer"], b"precious")
        self.scenario_set({"answer": GOOD_ANSWER})
        self.assertTrue(any("already exists" in r for r in self.refused()))
        self.assertEqual(paths["answer"].read_bytes(), b"precious")
        self.assertEqual(self.log_text(), "")

    def test_exclusive_claim_race_is_refused_not_overwritten(self):
        # Even if a guard missed it, the O_EXCL claim inside run_cell stops the overwrite.
        paths = rc.attempt_paths(self.root, "RQ-P-CG-r1", 1)
        rc.write_exclusive(paths["stderr"], b"precious stderr")
        self.scenario_set({"answer": GOOD_ANSWER})
        with mock.patch.object(rc, "guard", return_value=[]):
            with self.assertRaises(rc.RefusedError):
                self.run_it()
        self.assertEqual(paths["stderr"].read_bytes(), b"precious stderr")
        self.assertEqual(self.log_text(), "")

    def test_nonzero_exit_is_logged_with_a_provisional_status(self):
        self.scenario_set({"mode": "login"})
        res = self.run_it()
        self.assertEqual(res.exit_code, 1)
        self.assertEqual(dict(zip(check_cmd.LOG_COLUMNS, rc.log_rows(self.root)[0]))["status"],
                         "blocked:login")

    def test_status_command_works_without_approval(self):
        (self.root / "SUBMISSIONS-APPROVED").unlink()
        st = rc.status(self.root)
        self.assertTrue(st["unapproved"])
        self.assertEqual(st["budget_used"], 0)
        self.assertEqual(st["cells_planned"], 43)
        # ChatGPT: 2 probes + 18 matrix + 4 ladder; Gemini: marker + 14 matrix + 4 ladder.
        self.assertEqual((st["per_service"]["chatgpt"]["cells"],
                          st["per_service"]["gemini"]["cells"]), (24, 19))

    def test_status_counts(self):
        self.scenario_set({"answer": GOOD_ANSWER})
        self.run_it("RQ-P-CG-r1")
        self.check("RQ-P-CG-r1")
        self.run_it("RQ-Z-CG-r1")  # not yet checked
        st = rc.status(self.root)
        self.assertFalse(st["unapproved"])
        self.assertEqual(st["budget_used"], 2)
        cg = st["per_service"]["chatgpt"]
        self.assertEqual((cg["submitted"], cg["ok"], cg["unchecked"]), (2, 1, 1))
        self.assertEqual(st["per_cell"]["RQ-P-CG-r1"]["verdicts"], {"1": "ok"})
        self.assertEqual(st["per_cell"]["RQ-Z-CG-r1"]["verdicts"], {"1": "unchecked"})
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            self.assertEqual(rc.main(["--root", str(self.root), "status"]), 0)
        self.assertEqual(json.loads(out.getvalue())["budget_used"], 2)


class Idempotence(Base):
    def test_no_second_run_after_success(self):
        self.ran()
        self.assertTrue(any("already has a successful attempt" in r for r in self.refused(attempt=2)))
        self.assertTrue(any("already exists" in r for r in self.refused(attempt=1)))

    def test_unchecked_attempt_blocks_a_retry(self):
        self.scenario_set({"answer": GOOD_ANSWER})
        self.run_it()
        self.assertTrue(any("not been checked" in r for r in self.refused(attempt=2)))

    def test_attempts_are_consecutive(self):
        self.assertTrue(any("attempt 1" in r and "does not exist" in r
                            for r in self.refused(attempt=2)))

    def test_one_retry_after_a_failure_then_the_cap(self):
        self.assertEqual(self.ran(mode="refused", exit=1)["verdict"], "failed:refused")
        self.scenario_set({"mode": "refused"})
        self.run_it(attempt=2)
        self.assertEqual(self.check(attempt=2)["verdict"], "failed:refused")
        self.assertTrue(any("retry cap" in r for r in self.refused(attempt=3)))

    def test_probes_are_not_retried(self):
        self.scenario_set({"mode": "refused"})
        # PR-Z-CG needs its own inputs
        d = self.root / "inputs" / "PR-Z"
        d.mkdir(parents=True)
        (d / "archive.zip").write_bytes(b"PK")
        self.prompt_path("PR-Z-CG").write_text("probe\n")
        self.record_hashes()
        self.run_it("PR-Z-CG")
        self.assertEqual(self.check("PR-Z-CG")["verdict"], "failed:refused")
        self.assertTrue(any("retry cap" in r for r in self.refused("PR-Z-CG", 2)))

    def test_delivery_rejection_does_not_use_the_retry(self):
        self.assertEqual(self.ran(mode="paste")["verdict"], "rejected:delivery")
        self.scenario_set({"answer": GOOD_ANSWER})
        self.run_it(attempt=2)
        self.assertEqual(self.check(attempt=2)["verdict"], "ok")

    def test_existing_bad_log_line_refuses(self):
        rc.append_line_atomic(self.root / "submission-log.tsv", "garbage line", header=rc.LOG_HEADER)
        self.assertTrue(any("submission-log.tsv line" in r for r in self.refused()))


def stderr_for(plan_cell="RQ-P-CG-r1", uploads=("packed.md",), prompt=b"P\n", svc="chatgpt",
               typed=None, body="whole prompt typed; nothing pasted", prefix="", extra=()):
    """Delivery lines as the real command reports them: digest and length of the TRIMMED text."""
    trimmed = prompt.strip()
    typed = trimmed if typed is None else typed
    lines = [f"ask [{svc}] submitting: prompt {len(trimmed.decode())} chars, sha256 {sha(trimmed)}"]
    lines += [f"ask [{svc}] delivered: attachment {u} (3 bytes, sha256 ab)" for u in uploads]
    lines += [f"ask [{svc}] delivered: typed message {len(typed.decode())} chars, sha256 {sha(typed)}"]
    if body:
        lines.append(f"ask [{svc}] delivered: {body}")
    lines += list(extra)
    return "\n".join(prefix + ln if ln.startswith("ask") else ln for ln in lines) + "\n"


class DeliveryCheck(unittest.TestCase):
    PROMPT = b"P\n"
    DIG = [(1, hashlib.sha256(b"P").hexdigest())]

    def dc(self, stderr, expected=("packed.md",), **kw):
        return rc.delivery_check(stderr, list(expected), kw.pop("digests", self.DIG),
                                 kw.pop("service", "chatgpt"), **kw)

    def test_pass_and_tracing_prefix(self):
        self.assertTrue(self.dc(stderr_for())["pass"])
        r = self.dc(stderr_for(prefix="2026-11-26T10:00:00.123Z  INFO ah_cli::ask: "))
        self.assertTrue(r["pass"], r["reasons"])
        self.assertEqual(r["unclassified_lines"], [])

    def test_files_shape_set_must_match_exactly(self):
        names = ("a.md", "b.md", "MANIFEST.md")
        self.assertTrue(self.dc(stderr_for(uploads=names), expected=names)["pass"])
        r = self.dc(stderr_for(uploads=names[:2]), expected=names)
        self.assertFalse(r["pass"])
        self.assertIn("differ from expected", r["reasons"][0])
        self.assertFalse(self.dc(stderr_for(uploads=names + ("extra.md",)), expected=names)["pass"])

    def test_zip_expected_one(self):
        self.assertTrue(self.dc(stderr_for(uploads=("archive.zip",)), expected=("archive.zip",))["pass"])
        self.assertFalse(self.dc(stderr_for(uploads=("packed.md",)), expected=("archive.zip",))["pass"])

    def test_paste_and_review_md_fail(self):
        for body in ('PASTED prompt text as a "Pasted text" attachment, 20000 chars, sha256 ab',
                     "prompt text SENT AS review.md, 20000 chars, sha256 ab",
                     'prompt text sent as "other", 5 chars, sha256 ab'):
            r = self.dc(stderr_for(body=body))
            self.assertFalse(r["pass"], body)
            self.assertTrue(any("not typed" in x for x in r["reasons"]), r["reasons"])
        # the same lines are acceptable only when paste is intended (smoke arm)
        r = self.dc(stderr_for(body='PASTED prompt text as a "Pasted text" attachment, 1 chars, sha256 ab'),
                    allow_paste=True)
        self.assertTrue(r["pass"], r["reasons"])

    def test_review_md_as_an_attachment_name_fails(self):
        r = self.dc(stderr_for(uploads=("review.md",)), expected=("review.md",))
        self.assertTrue(any("inline concatenation" in x for x in r["reasons"]))

    def test_typed_message_must_be_the_prompt(self):
        r = self.dc(stderr_for(typed=b"something else\n"))
        self.assertFalse(r["pass"])
        self.assertTrue(any("is not the prompt" in x for x in r["reasons"]))

    def test_no_typed_line_and_no_body_line(self):
        s = stderr_for().replace("typed message", "typed-msg")
        self.assertFalse(self.dc(s)["pass"])
        r = self.dc(stderr_for(body=None))
        self.assertTrue(any("no 'whole prompt typed" in x for x in r["reasons"]))

    def test_no_delivery_record_at_all(self):
        r = self.dc("ask [chatgpt] submitting: prompt 2 chars, sha256 ab\nAnswer ready\n")
        self.assertFalse(r["pass"])
        self.assertTrue(any("no delivery record" in x for x in r["reasons"]))
        self.assertFalse(self.dc("")["pass"])

    def test_delivered_nothing_reported(self):
        r = self.dc("ask [chatgpt] delivered: nothing reported before the failure (x)\n")
        self.assertFalse(r["pass"])

    def test_wrong_service_in_log(self):
        self.assertFalse(self.dc(stderr_for(svc="gemini"))["pass"])

    def test_unknown_delivery_looking_lines_are_reported_not_guessed(self):
        r = self.dc(stderr_for(extra=["ask [chatgpt] delivered: something new", "other noise"]))
        self.assertEqual(r["unclassified_lines"], ["ask [chatgpt] delivered: something new"])
        self.assertTrue(r["pass"])  # unknown lines never turn a failure into a pass or the reverse
        self.assertEqual(r["other_line_count"], 1)

    def test_attached_lines_must_agree(self):
        r = self.dc(stderr_for(extra=["Attached [chatgpt]: other.md (3 bytes, sha256 ab)"]))
        self.assertFalse(r["pass"])


ANSI_INFO = "\x1b[2m2026-11-26T10:00:00.123456Z\x1b[0m \x1b[32m INFO\x1b[0m \x1b[2mah_cli::cloud_coding\x1b[0m\x1b[2m:\x1b[0m "
DEBUG_BUILD = "crates/ah-cli/src/cloud_coding.rs:321: "
PLAIN_INFO = "2026-11-26T10:00:00.123456Z  INFO ah_cli::cloud_coding: "


def ahlog_for(prefix=PLAIN_INFO, noise=True, **kw) -> str:
    """A per-attempt log file: DEBUG noise of a debug build plus the INFO delivery lines."""
    body = "".join(f"{prefix}{ln}\n" for ln in stderr_for(**kw).splitlines())
    noise_lines = ("2026-11-26T09:59:59.000000Z DEBUG ah_cli::provider: provider selection\n"
                   "2026-11-26T09:59:59.100000Z DEBUG ah_cli::provider: Electron RPC server is ready\n")
    return (noise_lines if noise else "") + body


class DeliverySources(unittest.TestCase):
    """Unit tests of where the delivery lines come from (stderr first, then the log file)."""

    DIG = [(1, sha(b"P"))]
    NO_LINES = "Attached [chatgpt]: packed.md (3 bytes, sha256 ab)\nConversation id [chatgpt]: c1\n"

    def dc(self, stderr, ahlog=None, **kw):
        return rc.delivery_check(stderr, ["packed.md"], self.DIG, "chatgpt", ahlog=ahlog, **kw)

    def test_log_file_only_is_the_source_and_noise_is_ignored(self):
        r = self.dc(self.NO_LINES, ahlog_for())
        self.assertTrue(r["pass"], r["reasons"])
        self.assertEqual(r["source"], "log")
        self.assertEqual(r["unclassified_lines"], [])

    def test_ansi_colour_and_the_debug_build_prefix_are_stripped(self):
        for prefix in (ANSI_INFO, PLAIN_INFO + DEBUG_BUILD, ANSI_INFO + DEBUG_BUILD,
                       ANSI_INFO + "\x1b[2m" + DEBUG_BUILD + "\x1b[0m"):
            with self.subTest(prefix=prefix):
                r = self.dc(self.NO_LINES, ahlog_for(prefix))
                self.assertTrue(r["pass"], r["reasons"])
                self.assertEqual(r["source"], "log")

    def test_stderr_first_and_agreeing_log_is_recorded(self):
        r = self.dc(stderr_for(), ahlog_for())
        self.assertTrue(r["pass"], r["reasons"])
        self.assertEqual(r["source"], "stderr")
        self.assertTrue(r["sources_agree"])

    def test_stderr_only_and_neither(self):
        self.assertEqual(self.dc(stderr_for())["source"], "stderr")
        r = self.dc(self.NO_LINES, "DEBUG noise only\n")
        self.assertFalse(r["pass"])
        self.assertEqual(r["source"], "none")
        self.assertTrue(any("no delivery record" in x for x in r["reasons"]))

    def test_disagreement_is_a_failure_not_a_guess(self):
        other = ahlog_for().replace("typed message 1 chars, sha256 ", "typed message 1 chars, sha256 00")
        r = self.dc(stderr_for(), other)
        self.assertFalse(r["pass"])
        self.assertFalse(r["sources_agree"])
        self.assertTrue(any("disagree" in x for x in r["reasons"]), r["reasons"])

    def test_more_than_one_run_in_the_log_is_a_failure(self):
        r = self.dc(self.NO_LINES, ahlog_for() + ahlog_for())
        self.assertFalse(r["pass"])
        self.assertTrue(any("submitting: prompt" in x and "2" in x for x in r["reasons"]), r["reasons"])
        r = self.dc(stderr_for() + stderr_for())
        self.assertFalse(r["pass"])

    def test_nothing_reported_record_in_the_log_file(self):
        log = ahlog_for(body=None).replace(
            f"{PLAIN_INFO}ask [chatgpt] delivered: attachment packed.md (3 bytes, sha256 ab)\n", "")
        log += (f"{PLAIN_INFO}ask [chatgpt] delivered: nothing reported before the failure "
                "(the message was not sent) service=chatgpt\n")
        r = self.dc(self.NO_LINES, log)
        self.assertFalse(r["pass"])
        self.assertTrue(any("nothing reported before the failure" in x for x in r["reasons"]))

    def test_the_prompt_length_is_counted_in_code_points(self):
        text = "Review \U0001F600\U0001F600 now"  # 2 emoji: 2 code points, 4 UTF-16 units
        prompt = text.encode() + b"\n"
        self.assertEqual(len(text.encode("utf-16-le")) // 2, len(text) + 2)
        ok = rc.delivery_check(stderr_for(prompt=prompt), ["packed.md"],
                               [(len(text), sha(text.encode()))], "chatgpt")
        self.assertTrue(ok["pass"], ok["reasons"])
        units = rc.delivery_check(stderr_for(prompt=prompt), ["packed.md"],
                                  [(len(text) + 2, sha(text.encode()))], "chatgpt")
        self.assertFalse(units["pass"])


class RunSources(Base):
    """Whole runs through the fake: the command is given a per-attempt log file."""

    def paths(self, cell="RQ-P-CG-r1", attempt=1):
        return rc.attempt_paths(self.root, cell, attempt)

    def set_prompt(self, cell, text):
        self.prompt_path(cell).write_bytes(text.encode("utf-8"))
        self.record_hashes()

    def test_the_command_gets_its_own_log_file_and_no_colour(self):
        dump = self.tmp / "env.json"
        with mock.patch.dict(os.environ, {"AH_LOG_FILE": "/shared/default.log", "NO_COLOR": "0"}):
            res = self.ran(sink="file", envdump=str(dump))
        got = json.loads(dump.read_text())
        self.assertEqual(got, {"AH_LOG_FILE": str(self.paths()["ahlog"]), "NO_COLOR": "1"})
        self.assertTrue(self.paths()["ahlog"].is_file())
        self.assertEqual(json.loads(self.paths()["meta"].read_text())["ah_log_file"], got["AH_LOG_FILE"])
        self.assertTrue(res["delivery"]["pass"], res["delivery"])

    def test_lines_in_the_log_file_only_pass_and_the_source_is_recorded(self):
        for cell, extra in (("RQ-P-CG-r1", {}), ("RQ-P-CG-r2", {"debug_build": True})):
            with self.subTest(extra):
                res = self.ran(cell, sink="file", **extra)
                self.assertEqual(res["verdict"], "ok", res["delivery"])
                self.assertEqual(res["delivery"]["source"], "log")
                self.assertNotIn("submitting:", self.paths(cell)["stderr"].read_text())
                self.assertIn("source: log", self.paths(cell)["delivery"].read_text())

    def test_lines_on_stderr_pass_and_the_source_is_recorded(self):
        res = self.ran(sink="stderr")
        self.assertEqual((res["verdict"], res["delivery"]["source"]), ("ok", "stderr"))
        self.assertIn("source: stderr", self.paths()["delivery"].read_text())
        self.assertEqual(self.paths()["ahlog"].read_bytes(), b"")

    def test_both_sinks_agreeing_pass_and_disagreeing_fail(self):
        res = self.ran(sink="both")
        self.assertEqual((res["verdict"], res["delivery"]["source"]), ("ok", "stderr"))
        res = self.ran("RQ-P-CG-r2", sink="both_differ")
        self.assertEqual(res["verdict"], "rejected:delivery")
        self.assertTrue(any("disagree" in x for x in res["delivery"]["reasons"]))

    def test_neither_sink_is_rejected_delivery(self):
        res = self.ran(sink="none")
        self.assertEqual((res["verdict"], res["delivery"]["source"]), ("rejected:delivery", "none"))

    def test_a_log_with_an_earlier_run_is_a_failure(self):
        res = self.ran(sink="file", earlier_run=True)
        self.assertEqual(res["verdict"], "rejected:delivery")
        self.assertTrue(any("submitting: prompt" in x for x in res["delivery"]["reasons"]))

    def test_a_prompt_with_surrounding_whitespace_is_compared_trimmed(self):
        raw = "  Review the files.  \n\n"
        for cell, sink in (("RQ-P-CG-r1", "file"), ("RQ-P-CG-r2", "stderr")):
            self.set_prompt(cell, raw)
            res = self.ran(cell, sink=sink)
            self.assertEqual(res["verdict"], "ok", (sink, res["delivery"]))
            meta = json.loads(self.paths(cell)["meta"].read_text())
            self.assertEqual(meta["prompt_sha256"], sha(raw.encode()))  # the raw file hash
            self.assertEqual(meta["prompt_sha256_trimmed"], sha(raw.strip().encode()))
            self.assertEqual(meta["prompt_chars_trimmed"], len(raw.strip()))
            self.assertNotEqual(meta["prompt_sha256"], meta["prompt_sha256_trimmed"])

    def test_the_untrimmed_text_is_not_what_the_log_reports(self):
        self.set_prompt("RQ-P-CG-r1", "  Review the files.  \n\n")
        res = self.ran(sink="file", mode="typed_raw")
        self.assertEqual(res["verdict"], "rejected:delivery")

    def test_an_emoji_prompt_counts_code_points(self):
        raw = "Review \U0001F600\U0001F600\U0001F600 files \u00e9\n"
        self.set_prompt("RQ-P-CG-r1", raw)
        res = self.ran(sink="file")
        self.assertEqual(res["verdict"], "ok", res["delivery"])
        meta = json.loads(self.paths()["meta"].read_text())
        self.assertEqual(meta["prompt_chars_trimmed"], len(raw.strip()))
        self.assertIn(f"typed message {len(raw.strip())} chars", self.paths()["ahlog"].read_text())
        self.assertNotEqual(len(raw.strip()), len(raw.strip().encode("utf-16-le")) // 2)

    def test_nothing_reported_before_the_failure_through_the_log_file(self):
        self.scenario_set({"answer": GOOD_ANSWER, "mode": "none", "sink": "file"})
        self.run_it()
        res = self.check()
        self.assertEqual(res["verdict"], "rejected:delivery")
        self.assertTrue(any("nothing reported" in x for x in res["delivery"]["reasons"]))

    def test_timeout_keeps_the_lines_written_before_the_kill(self):
        self.scenario_set({"mode": "hang_before_delivery", "sink": "file"})
        res = self.run_it(wall_limit_s=1)
        self.assertTrue(res.killed)
        self.assertIn("submitting: prompt", self.paths()["ahlog"].read_text())
        out = self.check()
        self.assertEqual((out["verdict"], out["is_answer"], out["delivery"]["source"]),
                         ("rejected:delivery", False, "log"))
        self.scenario_set({"mode": "sleep", "answer": GOOD_ANSWER, "sink": "file"})
        self.run_it("RQ-P-CG-r2", wall_limit_s=1)
        out = self.check("RQ-P-CG-r2")
        self.assertEqual((out["verdict"], out["delivery"]["pass"]), ("failed:cut", True))

    def test_an_existing_ahlog_blocks_the_run(self):
        self.paths()["ahlog"].parent.mkdir(parents=True, exist_ok=True)
        self.paths()["ahlog"].write_text("old\n")
        self.assertTrue(any("already exists" in x for x in self.refused()))
        self.assertFalse(self.paths()["answer"].exists())

    def test_a_check_of_an_attempt_without_an_ahlog_still_works(self):
        self.ran(sink="stderr")
        for k in ("ahlog", "check", "delivery"):
            self.paths()[k].unlink()
        self.assertEqual(self.check()["verdict"], "ok")


class HardChecks(Base):
    def test_good_answer_passes(self):
        res = self.ran()
        self.assertEqual((res["verdict"], res["flags"], res["is_answer"]), ("ok", [], True))
        self.assertTrue(res["meets_hard_checks"])
        paths = rc.attempt_paths(self.root, "RQ-P-CG-r1", 1)
        self.assertTrue(paths["delivery"].read_text().startswith("PASS"))
        self.assertEqual(json.loads(paths["check"].read_text())["verdict"], "ok")
        self.assertEqual(self.check()["verdict"], "ok")  # idempotent re-check

    def test_files_shape_through_the_fake(self):
        res = self.ran("RQ-F-CG-r1")
        self.assertTrue(res["delivery"]["pass"], res["delivery"])
        self.assertEqual(res["delivery"]["uploaded"], ["MANIFEST.md", "a.md", "b.md"])

    def test_paste_is_rejected_delivery_not_a_format_failure(self):
        res = self.ran(mode="paste")
        self.assertEqual(res["verdict"], "rejected:delivery")
        self.assertFalse(res["meets_hard_checks"])
        self.assertIsNone(res["failure"])
        self.assertTrue(rc.attempt_paths(self.root, "RQ-P-CG-r1", 1)["delivery"].read_text()
                        .startswith("FAIL"))

    def test_each_delivery_failure_class_through_the_fake(self):
        for mode in ("reviewmd", "dropped", "extra", "typed_wrong", "typed_raw", "no_typed", "nobody", "none"):
            with self.subTest(mode):
                res = self._one(mode)
                self.assertEqual(res["verdict"], "rejected:delivery", res["delivery"]["reasons"])

    def _one(self, mode):
        cell = "RQ-F-CG-r1" if mode in ("dropped", "extra") else "RQ-P-CG-r1"
        self.scenario_set({"answer": GOOD_ANSWER, "mode": mode})
        n = 1
        while rc.attempt_paths(self.root, cell, n)["answer"].exists():
            n += 1
        # Bypass the retry/consecutive guards: this loop only exercises the checker.
        with mock.patch.object(rc, "guard", return_value=[]):
            self.run_it(cell, n)
        return self.check(cell, n)

    def test_weird_line_is_reported_unclassified(self):
        res = self.ran(mode="weird")
        self.assertEqual(res["verdict"], "ok")
        self.assertEqual(len(res["delivery"]["unclassified_lines"]), 1)

    def test_short_answer_is_flagged_not_failed(self):
        res = self.ran(answer="HIGH / a.md :: S / p / s / f\n## External dependencies I could not verify\n")
        self.assertEqual(res["verdict"], "ok")
        self.assertIn("short", res["flags"])
        self.assertFalse(res["meets_hard_checks"])
        self.assertLess(res["answer_chars"], 400)

    def test_length_boundary(self):
        base = "HIGH / a.md :: S / p / s / f\n## External dependencies I could not verify\n"
        for n, short in ((399, True), (400, False)):
            ans = base + "x" * (n - len(base))
            res = rc.check_answer(cell=rc.get_cell("RQ-P-CG-r1"), answer=ans, stderr=stderr_for(),
                                  meta=self.meta())
            self.assertEqual("short" in res["flags"], short, n)

    def meta(self, **over):
        m = {"prompt_chars": 2, "prompt_sha256": sha(b"P\n"), "prompt_sha256_trimmed": sha(b"P"),
             "prompt_chars_trimmed": 1, "expected_uploads": ["packed.md"], "attempt": 1,
             "exit_code": 0, "killed": False, "wall_seconds": 100.0, "timeout_s": 3600}
        m.update(over)
        return m

    def run_check(self, answer=GOOD_ANSWER, stderr=None, **over):
        config = over.pop("config", None)
        return rc.check_answer(cell=rc.get_cell("RQ-P-CG-r1"), answer=answer,
                               stderr=stderr or stderr_for(), meta=self.meta(**over),
                               config=config)

    def test_no_externals_and_not_last(self):
        base = GOOD_ANSWER.split("## External")[0]
        self.assertEqual(self.run_check(answer=base)["flags"], ["no-externals"])
        res = self.run_check(answer=GOOD_ANSWER + "\n## Appendix\n\nmore text\n")
        self.assertEqual(res["flags"], ["externals-not-last"])
        # a list under the externals heading is not a following section
        res = self.run_check(answer=GOOD_ANSWER + "- another item\n\n### Sub-point\n")
        self.assertEqual(res["flags"], [])
        # a bold/plain externals title: any later heading ends it
        plain = base + "**External dependencies I could not verify**\n- x\n## Next\n"
        self.assertEqual(self.run_check(answer=plain)["flags"], ["externals-not-last"])
        # quality flags never fail a cell
        self.assertEqual(self.run_check(answer=base)["verdict"], "ok")

    def test_cannot_open_lines(self):
        ans = "CANNOT_OPEN: a.md\nCANNOT_OPEN: b.md\n" + FILLER * 5
        res = self.run_check(answer=ans)
        self.assertEqual((res["verdict"], res["failure"]), ("failed:cannot-open", "cannot-open"))

    def test_cannot_open_when_no_location_resolves(self):
        res = self.ran(answer="HIGH / nothing.md :: S / p / s / f\n" + FILLER * 5
                       + "\n## External dependencies I could not verify\n- x\n")
        self.assertEqual(res["verdict"], "failed:cannot-open")
        self.assertTrue(any("0 of 1 locations" in n for n in res["notes"]))

    def test_refused_and_blocked_and_defect(self):
        res = self.ran(mode="refused")
        self.assertEqual((res["verdict"], res["failure"]), ("failed:refused", "refused"))
        res = self.run_check(answer="", stderr="error: not_authenticated\n", exit_code=1)
        self.assertEqual(res["verdict"], "blocked:login")
        res = self.run_check(answer="", stderr="usage limit reached, resets at 5pm\n", exit_code=1)
        self.assertEqual(res["verdict"], "blocked:limit")
        res = self.run_check(answer="", stderr=stderr_for() + "Error: weird\n", exit_code=4)
        self.assertEqual(res["verdict"], "rejected:defect")
        self.assertFalse(res["is_answer"])

    def test_timeout_boundary_and_truthfulness(self):
        self.assertEqual(self.run_check(wall_seconds=3539)["verdict"], "ok")
        res = self.run_check(wall_seconds=3540)
        self.assertEqual((res["verdict"], res["failure"], res["is_answer"], res["timed_out"]),
                         ("failed:cut", "cut", False, True))
        self.assertEqual(self.run_check(wall_seconds=3700, killed=True, exit_code=-9)["verdict"],
                         "failed:cut")
        # the flags of a cut answer are still listed, but it is never an answer
        self.assertFalse(self.run_check(wall_seconds=3600)["meets_hard_checks"])

    def test_check_back_later_placeholder_is_cut(self):
        res = self.run_check(answer="Check back later for your Deep Think result.")
        self.assertEqual(res["verdict"], "failed:cut")

    def test_completion_line_only_when_enforced(self):
        cfg = rc.Config(completion_line_regex=r"answer complete", completion_line_enforced=False)
        self.assertEqual(self.run_check(config=cfg)["verdict"], "ok")
        cfg = rc.Config(completion_line_regex=r"answer complete", completion_line_enforced=True)
        self.assertEqual(self.run_check(config=cfg)["verdict"], "failed:cut")
        ok = self.run_check(config=cfg, stderr=stderr_for() + "answer complete\n")
        self.assertEqual(ok["verdict"], "ok")

    def test_killed_with_no_delivery_record_is_a_delivery_defect_not_a_cut(self):
        self.scenario_set({"mode": "hang_before_delivery"})
        res = self.run_it(wall_limit_s=1)
        self.assertTrue(res.killed)
        out = self.check()
        self.assertEqual((out["verdict"], out["is_answer"]), ("rejected:delivery", False))

    def test_real_timeout_kills_the_process_and_is_not_an_answer(self):
        self.scenario_set({"mode": "sleep", "answer": GOOD_ANSWER})
        t0 = time.monotonic()
        res = self.run_it(wall_limit_s=1)
        self.assertLess(time.monotonic() - t0, 30)
        self.assertTrue(res.killed)
        self.assertEqual(dict(zip(check_cmd.LOG_COLUMNS, rc.log_rows(self.root)[0]))["status"],
                         "failed:cut")
        out = self.check()
        self.assertEqual((out["verdict"], out["failure"], out["is_answer"]), ("failed:cut", "cut", False))
        self.assertTrue(out["timed_out"])
        with contextlib.redirect_stdout(io.StringIO()):
            self.assertEqual(rc.main(["--root", str(self.root), "check", "RQ-P-CG-r1"]), 1)

    def test_check_refuses_when_files_are_missing(self):
        with self.assertRaises(rc.CheckError):
            self.check()

    def test_saved_check_that_differs_raises(self):
        self.ran()
        paths = rc.attempt_paths(self.root, "RQ-P-CG-r1", 1)
        paths["answer"].write_text(GOOD_ANSWER + "\n## Appendix\n")
        with self.assertRaises(rc.CheckError):
            self.check()

    def test_probe_canaries(self):
        d = self.root / "inputs" / "PR-F13"
        (d / "files").mkdir(parents=True)
        for n in ("f01.md", "MANIFEST.md"):
            (d / "files" / n).write_text("CANARY-ab\n")
        (d / "canaries.tsv").write_text("f01.md\tab\nMANIFEST.md\tcd\n")
        self.prompt_path("PR-F13-CG").write_text("probe\n")
        self.record_hashes()
        self.scenario_set({"answer": "f01.md: ab\nMANIFEST.md: cd\n"})
        self.run_it("PR-F13-CG")
        res = self.check("PR-F13-CG")
        self.assertEqual(res["verdict"], "ok")
        self.assertEqual(res["canaries"], {"checked": True, "correct": 2, "total": 2, "pass": True})
        self.assertEqual(res["flags"], [])  # a probe is not a review: no quality flags


class AllCellsDryRun(Base):
    """`plan --dry-run` on every one of the 43 planned cells, with no approval file.

    The fixture builds the whole input tree in miniature (every cluster the cell index
    names, in the shapes it uses) with the SAME builder for the keys as `layout.py`, so
    the test fails when the cell index and the layout disagree about what a cell needs."""

    def setUp(self):
        super().setUp()
        (self.root / "SUBMISSIONS-APPROVED").unlink()
        inputs = self.root / "inputs"
        for cell in rc.cell_index().values():
            if cell.cluster in ("", "RQ"):
                continue
            d = inputs / cell.cluster
            d.mkdir(parents=True, exist_ok=True)
            if cell.fmt == "P":
                (d / "packed.md").write_text(MANIFEST + f"## `a.md`\n{cell.cluster}\n", encoding="utf-8")
                if cell.kind in ("matrix", "ladder"):
                    (d / "MANIFEST.md").write_text(MANIFEST, encoding="utf-8")
            elif cell.fmt == "Z":
                (d / "archive.zip").write_bytes(b"PK\x03\x04" + cell.cluster.encode())
            else:
                (d / "files").mkdir(exist_ok=True)
                (d / "files" / "a.md").write_text(f"alpha {cell.cluster}\n", encoding="utf-8")
                (d / "files" / "MANIFEST.md").write_text(MANIFEST, encoding="utf-8")
        self.record_hashes()

    def dry(self, cell: str, verb=("plan", "--dry-run")) -> tuple[int, dict, str]:
        out, err = io.StringIO(), io.StringIO()
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            code = rc.main(["--root", str(self.root), verb[0], cell, *verb[1:]])
        return code, json.loads(out.getvalue()) if out.getvalue() else {}, err.getvalue()

    def test_every_planned_cell_passes_with_no_approval_file(self):
        self.assertFalse((self.root / "SUBMISSIONS-APPROVED").exists())
        for name in rc.cell_index():
            code, data, err = self.dry(name)
            self.assertEqual(code, 0, f"{name}: {err}")
            self.assertTrue(data["dry_run"]["ok"], name)
            self.assertEqual(check_cmd.check(data["argv"]), [], name)
            self.assertEqual(data["prompt_path"], str(self.prompt_path(name)))
            self.assertTrue(all(h["status"] == "match" and len(h["sha256"]) == 64
                                for h in data["hashes"]), (name, data["hashes"]))
        self.assertEqual(len(rc.cell_index()), 43)

    def test_run_dry_run_is_the_same_report(self):
        for name in ("LD3-P-GM-r2", "PR-F13-CG", "PR-M-GM", "BP-Z-CG-r1"):
            self.assertEqual(self.dry(name)[0], 0, name)
            self.assertEqual(self.dry(name, ("run", "--dry-run"))[0], 0, name)

    def test_a_changed_prompt_or_input_fails_the_dry_run_and_names_it(self):
        self.prompt_path("RS-F-CG-r1").write_text("changed\n")
        code, data, err = self.dry("RS-F-CG-r1")
        self.assertEqual(code, 2)  # a prompt that differs from its record cannot even be planned
        self.assertIn("differs from inputs-manifest.md", err)
        (self.root / "inputs/LD2/packed.md").write_text("changed\n")
        code, data, err = self.dry("LD2-P-CG-r1")
        self.assertEqual((code, "LD2/packed.md: MISMATCH" in err), (1, True))

    def test_an_unrecorded_input_fails_the_dry_run_but_not_a_bare_plan(self):
        self.record_hashes(skip=("BP/archive.zip",))
        code, _, err = self.dry("BP-Z-GM-r1")
        self.assertEqual((code, "BP/archive.zip: unrecorded" in err), (1, True))
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            self.assertEqual(rc.main(["--root", str(self.root), "plan", "BP-Z-GM-r1"]), 0)

    def test_a_rung_without_a_manifest_fails_the_dry_run(self):
        (self.root / "inputs/LD3/MANIFEST.md").unlink()
        code, _, err = self.dry("LD3-P-CG-r2")
        self.assertEqual((code, "LD3/MANIFEST.md: missing" in err), (1, True))

    def test_run_without_the_approval_file_still_refuses_for_every_cell(self):
        for name in ("RS-P-CG-r1", "LD2-P-GM-r1", "PR-Z-CG", "PR-M-GM"):
            reasons = self.refused(name)
            self.assertTrue(any("not approved" in r for r in reasons), (name, reasons))
        self.assertEqual(self.log_text(), "")
        self.assertFalse((self.root / "answers").exists())


class LayoutPaths(Base):
    """layout.py is the one place that maps a cell id to paths (PROTOCOL-GAPS-2 items 1, 2, 3, 16)."""

    def test_cell_ids_agree_with_the_cell_index(self):
        for c in rc.cell_index().values():
            self.assertEqual(layout.parse_cell_id(c.cell), (c.cluster, c.fmt), c.cell)

    def test_attempt_files_follow_protocol_section_6(self):
        L = layout.Layout(self.root, self.root / "inputs")
        p1, p2 = L.attempt_paths("RQ-P-CG-r1", 1), L.attempt_paths("RQ-P-CG-r1", 2)
        self.assertEqual(p1["answer"], self.root / "answers/raw/RQ-P-CG-r1.md")
        self.assertEqual(p1["stderr"], self.root / "answers/raw/RQ-P-CG-r1.stderr")
        self.assertEqual(p1["delivery"], self.root / "answers/raw/RQ-P-CG-r1.delivery")
        self.assertEqual(p1["ahlog"], self.root / "answers/raw/RQ-P-CG-r1.ahlog")
        self.assertEqual(p2["ahlog"], self.root / "answers/raw/RQ-P-CG-r1.a2.ahlog")
        self.assertEqual(p2["answer"], self.root / "answers/raw/RQ-P-CG-r1.a2.md")
        self.assertEqual(p2["stderr"], self.root / "answers/raw/RQ-P-CG-r1.a2.stderr")
        self.assertEqual(p2["check"], self.root / "answers/raw/RQ-P-CG-r1.a2.check.json")
        self.assertEqual(L.prompt("LD3-P-GM-r2"), self.root / "inputs/LD3-P-GM-r2/prompt.txt")

    def test_answer_names_round_trip_and_strays_are_not_answers(self):
        for cell, n in (("RQ-P-CG-r1", 1), ("RQ-P-CG-r1", 2), ("LD2-P-GM-r2", 11), ("PR-F13-CG", 1)):
            name = layout.stem(cell, n) + ".md"
            self.assertEqual(layout.parse_answer_name(name), (cell, n))
        for stray in ("RQ-P-CG-r1.stderr", "RQ-P-CG-r1.check.json", "RQ-P-CG-r1.a1.md",
                      "notes.md", "RQ-P-CG-r1.a0.md", ".md"):
            self.assertIsNone(layout.parse_answer_name(stray), stray)
        with self.assertRaises(layout.LayoutError):
            layout.stem("RQ-P-CG-r1", 0)
        with self.assertRaises(layout.LayoutError):
            layout.parse_cell_id("RQ-X-CG-r1")

    def test_a_run_writes_exactly_the_layout_paths(self):
        self.scenario_set({"answer": GOOD_ANSWER})
        self.run_it()
        self.check()
        names = sorted(p.name for p in (self.root / "answers/raw").iterdir())
        self.assertEqual(names, ["RQ-P-CG-r1.ahlog", "RQ-P-CG-r1.check.json", "RQ-P-CG-r1.delivery", "RQ-P-CG-r1.md",
                                 "RQ-P-CG-r1.meta.json", "RQ-P-CG-r1.stderr"])
        self.assertFalse((self.root / "answers/RQ-P-CG-r1").exists())

    def test_blind_reads_scored_answers_from_the_same_layout(self):
        L = layout.Layout(self.root, self.root / "inputs")
        self.scenario_set({"answer": GOOD_ANSWER})
        self.run_it()
        self.assertEqual(L.scored(), {})  # not checked yet: not scored
        self.check()
        self.assertEqual(L.scored(), {"RQ-P-CG-r1": (1, self.root / "answers/raw/RQ-P-CG-r1.md")})
        self.scenario_set({"answer": ""})
        self.run_it("RQ-Z-CG-r1")
        self.check("RQ-Z-CG-r1")  # empty answer at exit 0: cannot-open, not scored
        self.assertEqual(sorted(L.scored()), ["RQ-P-CG-r1"])

    def test_bulk_directory_choice_order(self):
        root = self.root
        self.assertEqual(layout.Layout.resolve(root, environ={}).bulk, root / "inputs")
        root.joinpath("inputs", layout.BULK_POINTER).write_text("/somewhere/bulk\n")
        self.assertEqual(layout.Layout.resolve(root, environ={}).bulk, Path("/somewhere/bulk"))
        self.assertEqual(layout.Layout.resolve(root, environ={layout.BULK_ENV: "/env"}).bulk,
                         Path("/env"))
        self.assertEqual(layout.Layout.resolve(root, "/arg", {layout.BULK_ENV: "/env"}).bulk,
                         Path("/arg"))

    def test_bulk_directory_moves_every_shape_but_not_the_prompts(self):
        bulk = self.tmp / "bulk"
        shutil.copytree(self.root / "inputs" / "RQ", bulk / "RQ")
        shutil.rmtree(self.root / "inputs" / "RQ")
        lines = []
        for p in sorted(bulk.rglob("*")):
            if p.is_file():
                lines.append(f"{sha(p.read_bytes())}  RQ/{p.relative_to(bulk / 'RQ').as_posix()}")
        text = (self.root / "inputs-manifest.md").read_text() + "\n".join(lines) + "\n"
        (self.root / "inputs-manifest.md").write_text(text)
        cfg = rc.Config(host="h", profiles=self.config.profiles, inputs_dir=str(bulk))
        plan = rc.build_plan(self.root, "RQ-F-CG-r1", cfg)
        self.assertEqual(plan.uploads[0].parent, bulk / "RQ" / "files")
        self.assertEqual(plan.prompt_path, self.root / "inputs/RQ-F-CG-r1/prompt.txt")
        self.assertEqual(rc.guard(self.root, plan, 1, cfg), [])

    def test_one_upload_flag_for_every_shape(self):
        for cell in ("RQ-P-CG-r1", "RQ-F-CG-r1", "RQ-Z-CG-r1"):
            argv = rc.build_plan(self.root, cell, self.config).argv
            self.assertEqual({a for a in argv if a in ("--upload", "--attach-file")}, {"--upload"})
        self.assertEqual(rc.Config().attach_flag, layout.UPLOAD_FLAG)


class CliPaths(Base):
    def test_plan_cli_prints_json(self):
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            self.assertEqual(rc.main(["--root", str(self.root), "plan", "RQ-F-GM-r1"]), 0)
        data = json.loads(out.getvalue())
        self.assertEqual(data["expected_uploads"], ["a.md", "b.md", "MANIFEST.md"])
        self.assertEqual(data["argv"][:3], ["ah", "ask", "--deep-think"])

    def test_plan_cli_error_code(self):
        err = io.StringIO()
        with contextlib.redirect_stderr(err):
            self.assertEqual(rc.main(["--root", str(self.root), "plan", "NOPE"]), 2)

    def test_script_runs_under_isolated_mode(self):
        r = subprocess.run([sys.executable, "-I", str(HERE / "run_cell.py"), "--root",
                            str(self.root), "status"], capture_output=True, text=True, timeout=60)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertTrue(json.loads(r.stdout)["unapproved"] is False)


if __name__ == "__main__":
    unittest.main()
