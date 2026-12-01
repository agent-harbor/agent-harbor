#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# cspell:ignore incognito PLUM argv fsync flock killpg mkdir stdin devnull ahlog
# cspell:ignore chatgpt canonicalise tracebacks unclassified strerror fdir adir mpath mkey nbytes refus normalise
"""Run ONE review cell of the spec-review experiment (protocol sections 2, 5.2, 6, 7).

This is the harness the operator-approved submissions go through, so that
nothing else has to be written when approval arrives. Stdlib only; run with
``python3 -I`` (the script puts its own directory on ``sys.path`` for
``check_cmd`` and ``blind``, because ``-I`` removes it).

Commands (``--root`` is ``experiment/``; ``--ah`` replaces argv[0] so a test can
inject a stub)::

    python3 -I run_cell.py plan   RQ-P-CG-r1
    python3 -I run_cell.py run    RQ-P-CG-r1 --attempt 1 [--dry-run]
    python3 -I run_cell.py check  RQ-P-CG-r1 --attempt 1
    python3 -I run_cell.py status

Hard rules this file enforces (protocol section 0):

* Only ``ah ask --deep-think`` is ever built. Every argv passes
  ``check_cmd.check`` (token-exact) in ``plan``, before anything else.
* ``run`` contacts a service only when ALL of the guards in ``guard`` hold
  (approval file naming a person, budget not exhausted, inputs match the
  recorded sha256, Gemini isolation record, no earlier success). ``--dry-run``
  prints the plan and never reads the approval file.
* Nothing is overwritten: the answer, ``-v`` log and metadata files are created
  with ``O_EXCL``; the submission log is only appended to, under an exclusive
  lock, in one ``write``.

Layout read and written (all under ``--root``): every path comes from
``layout.py``, which also documents it (prompts at ``inputs/<cell>/prompt.txt``,
the shapes under the bulk inputs directory, answers at
``answers/raw/<cell>[.a<N>].md`` with ``.stderr``, ``.delivery``, ``.meta.json``
and ``.check.json`` beside them, ``inputs-manifest.md`` with one
``<sha256>  <key>`` line per recorded hash).

The ``-v`` delivery line formats are those of the D10 prototype on the branch
``feat/ask-real-attachments`` (``crates/ah-cli/src/ask_upload.rs``,
``specs/CLI/ai-workflow.md``); they are parsed tolerantly (a tracing prefix is
allowed) and every delivery-looking line that matches none of them is reported
in ``unclassified_lines`` instead of being guessed at.
"""

from __future__ import annotations

import argparse
import dataclasses
import hashlib
import json
import os
import platform
import re
import shlex
import signal
import subprocess
import sys
import time
from dataclasses import dataclass
from datetime import date, datetime, timezone
from pathlib import Path

HERE = Path(__file__).resolve().parent
# `python3 -I` drops the script directory from sys.path; the sibling tools are
# wanted, so add it back explicitly (and only that directory).
if str(HERE) not in sys.path:
    sys.path.insert(0, str(HERE))
import check_cmd  # noqa: E402
import blind  # noqa: E402
import layout  # noqa: E402

DEFAULT_ROOT = HERE.parent / "experiment"
TIMEOUT_S = int(check_cmd.REQUIRED_TIMEOUT)  # protocol C3
DEFAULT_GRACE_S = 120  # hard wall-clock limit is --timeout plus this
CUT_MARGIN_S = 60  # protocol 5.2 item 2: wall-clock within 60 s of --timeout is `cut`
ANSWER_MIN_CHARS = 400  # protocol 5.2 item 3
MAX_FAILED_ATTEMPTS = 2  # protocol section 8: one retry per cell
SERVICES = {"CG": "chatgpt", "GM": "gemini"}
EXTERNALS_PHRASE = "External dependencies I could not verify"
# Names a delivery check treats as "inline concatenation" evidence (protocol 5.2 item 1b).
PASTE_ARTEFACT_NAMES = ("review.md", "Pasted text")
UNKNOWN = "-"
MANIFEST_NAME = layout.MANIFEST_NAME


class RunCellError(Exception):
    """Base class: raised instead of exiting, so the module is usable as a library."""


class PlanError(RunCellError):
    """No valid command can be built for the cell (or the command fails check_cmd)."""


class RefusedError(RunCellError):
    """A guard of ``run`` is not satisfied; ``reasons`` lists every failed guard."""

    def __init__(self, reasons: list[str]):
        self.reasons = list(reasons)
        super().__init__("refused: " + "; ".join(self.reasons))


class CheckError(RunCellError):
    """A saved attempt cannot be checked (a file is missing or inconsistent)."""


# --------------------------------------------------------------------------
# The 43-cell index (protocol 2.3; scoring sheet Part 1)
# --------------------------------------------------------------------------
@dataclass(frozen=True)
class Cell:
    cell: str
    kind: str  # "matrix" | "ladder" | "probe" | "marker"
    cluster: str  # inputs/<cluster>; "" for the marker test
    fmt: str  # "P" | "F" | "Z" | "" (marker: a typed question, no attachment)
    service: str  # "chatgpt" | "gemini"
    prompt: str  # which prompt text the cell types (P, F, Z, PR-F13, PR-Z, PR-M-GM); its file is
    # inputs/<cell>/prompt.txt (layout.py), one copy per cell

    @property
    def code(self) -> str:
        return "CG" if self.service == "chatgpt" else "GM"

    @property
    def max_attempts_failed(self) -> int:
        """Failed attempts after which no further attempt is allowed (probes: no retry)."""
        return 1 if self.kind in ("probe", "marker") else MAX_FAILED_ATTEMPTS


def cell_index() -> dict[str, Cell]:
    """Every planned submission, in the order of the scoring sheet's Part 1 table
    grouped by kind: 3 probes, 32 matrix cells, 8 ladder cells = 43."""
    cells: dict[str, Cell] = {}

    def add(c: Cell) -> None:
        assert c.cell not in cells, c.cell
        cells[c.cell] = c

    add(Cell("PR-M-GM", "marker", "", "", "gemini", "PR-M-GM"))
    add(Cell("PR-Z-CG", "probe", "PR-Z", "Z", "chatgpt", "PR-Z"))
    add(Cell("PR-F13-CG", "probe", "PR-F13", "F", "chatgpt", "PR-F13"))
    for rep in ("r1", "r2"):
        for cluster in ("RQ", "RS", "BP"):
            for fmt in ("P", "F", "Z"):
                for code, service in SERVICES.items():
                    # 13 files against Gemini's 10-file cap: not-run:predicted (2.1).
                    if cluster == "RS" and code == "GM" and fmt in ("F", "Z"):
                        continue
                    add(Cell(f"{cluster}-{fmt}-{code}-{rep}", "matrix", cluster, fmt,
                             service, fmt))
    for rung in ("LD2", "LD3"):
        for rep in ("r1", "r2"):
            for code, service in SERVICES.items():
                add(Cell(f"{rung}-P-{code}-{rep}", "ladder", rung, "P", service, "P"))
    return cells


def get_cell(name: str) -> Cell:
    try:
        return cell_index()[name]
    except KeyError:
        raise PlanError(f"{name!r} is not one of the {len(cell_index())} planned cells") from None


# --------------------------------------------------------------------------
# Small file helpers
# --------------------------------------------------------------------------
def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    try:
        with open(path, "rb") as f:
            for chunk in iter(lambda: f.read(1 << 20), b""):
                h.update(chunk)
    except OSError as e:
        raise RunCellError(f"cannot read {path}: {e.strerror or e}") from e
    return h.hexdigest()


def sha256_text(text: str) -> str:
    return hashlib.sha256(text.encode("utf-8")).hexdigest()


def utc_now() -> str:
    return datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def open_exclusive(path: Path) -> int:
    """Create ``path`` for writing, failing if it exists (nothing is overwritten)."""
    path.parent.mkdir(parents=True, exist_ok=True)
    try:
        return os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o644)
    except FileExistsError:
        raise RefusedError([f"{path} already exists; nothing is overwritten"]) from None


def write_all(fd: int, data: bytes) -> None:
    """Write everything to ``fd``, sync and close it."""
    try:
        view = memoryview(data)
        while view:
            view = view[os.write(fd, view):]
        os.fsync(fd)
    finally:
        os.close(fd)


def write_exclusive(path: Path, data: bytes) -> None:
    write_all(open_exclusive(path), data)


def append_line_atomic(path: Path, line: str, header: str | None = None) -> None:
    """Append one line to ``path`` in a single ``write`` on an ``O_APPEND`` fd,
    under an exclusive ``flock``; write ``header`` first when the file is new."""
    import fcntl  # POSIX only; the experiment runs on macOS and Linux hosts

    if "\n" in line.rstrip("\n"):
        raise RunCellError("a log line must be a single line")
    path.parent.mkdir(parents=True, exist_ok=True)
    fd = os.open(path, os.O_WRONLY | os.O_APPEND | os.O_CREAT, 0o644)
    try:
        fcntl.flock(fd, fcntl.LOCK_EX)
        data = line.rstrip("\n") + "\n"
        if header is not None and os.fstat(fd).st_size == 0:
            data = header.rstrip("\n") + "\n" + data
        view = memoryview(data.encode("utf-8"))
        while view:
            view = view[os.write(fd, view):]
        os.fsync(fd)
    finally:
        os.close(fd)  # closing releases the lock


# --------------------------------------------------------------------------
# Configuration
# --------------------------------------------------------------------------
@dataclass(frozen=True)
class Config:
    host: str = ""
    ah_version: str = UNKNOWN
    attach_flag: str = layout.UPLOAD_FLAG  # D10 prototype; protocol section 7 still says --attach-file
    driver: str = "electron"
    profiles: dict | None = None  # service -> {"browser_profile": str|None, "browser": str|None}
    grace_s: int = DEFAULT_GRACE_S
    completion_line_regex: str | None = None
    completion_line_enforced: bool = False
    inputs_dir: str | None = None  # bulk inputs directory (layout.Layout.resolve)

    def service(self, service: str) -> dict:
        return (self.profiles or {}).get(service) or {}


def load_config(path: Path | None) -> Config:
    """Read ``run-config.json``. A missing file gives the defaults (no profile);
    a malformed one raises. Keys: host, ah_version, attach_flag, driver,
    grace_s, completion_line_regex, completion_line_enforced, inputs_dir and
    ``services`` = {chatgpt|gemini: {browser_profile, browser}}."""
    if path is None or not path.exists():
        return Config(host=platform.node())
    try:
        raw = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, ValueError) as e:
        raise RunCellError(f"cannot read config {path}: {e}") from e
    if not isinstance(raw, dict):
        raise RunCellError(f"config {path} must be a JSON object")
    services = raw.get("services") or {}
    if not isinstance(services, dict) or any(k not in SERVICES.values() for k in services):
        raise RunCellError("config 'services' must map chatgpt / gemini to objects")
    cfg = Config(
        host=str(raw.get("host") or platform.node()),
        ah_version=str(raw.get("ah_version") or UNKNOWN),
        attach_flag=str(raw.get("attach_flag") or layout.UPLOAD_FLAG),
        driver=str(raw.get("driver") or "electron"),
        profiles=services,
        grace_s=int(raw.get("grace_s", DEFAULT_GRACE_S)),
        completion_line_regex=raw.get("completion_line_regex") or None,
        completion_line_enforced=bool(raw.get("completion_line_enforced", False)),
        inputs_dir=str(raw["inputs_dir"]) if raw.get("inputs_dir") else None,
    )
    if not re.fullmatch(r"--[a-z][a-z0-9-]*", cfg.attach_flag):
        raise RunCellError(f"config attach_flag {cfg.attach_flag!r} is not a long flag")
    if cfg.attach_flag in check_cmd.FORBIDDEN:
        raise RunCellError(f"config attach_flag {cfg.attach_flag!r} is forbidden")
    return cfg


# --------------------------------------------------------------------------
# Recorded hashes (inputs-manifest.md) - the line format is defined in layout.py
# --------------------------------------------------------------------------
def recorded_hashes(text: str) -> dict[str, str]:
    """``key -> sha256`` from ``inputs-manifest.md`` (``layout.parse_recorded_hashes``:
    one digest and one key per line, ``sha256sum`` spacing or a table row)."""
    try:
        return layout.parse_recorded_hashes(text)
    except layout.LayoutError as e:
        raise RunCellError(str(e)) from e


def load_recorded(root: Path) -> dict[str, str]:
    path = layout.Layout(root, root).inputs_manifest
    try:
        return recorded_hashes(path.read_text(encoding="utf-8"))
    except FileNotFoundError:
        return {}
    except OSError as e:
        raise RunCellError(f"cannot read {path}: {e.strerror or e}") from e


def lay(root: Path, config: "Config | None" = None) -> layout.Layout:
    """The layout of ``root`` with the bulk directory chosen as ``layout.py`` says."""
    try:
        return layout.Layout.resolve(root, config.inputs_dir if config else None)
    except layout.LayoutError as e:
        raise RunCellError(str(e)) from e


# --------------------------------------------------------------------------
# Plan
# --------------------------------------------------------------------------
@dataclass(frozen=True)
class Plan:
    cell: Cell
    argv: list[str]  # canonical, argv[0] == "ah": what is checked and logged
    prompt_path: Path
    prompt_text: str
    prompt_sha256: str
    uploads: list[Path]
    expected_uploads: list[str]
    input_sha256: str  # "-" for the marker test
    profile: str
    driver: str
    warnings: list[str]
    keys: list[str]  # recorded-hash keys the inputs must match
    lay: layout.Layout  # where every file of the cell lives
    hash_report: list[dict]  # per prompt/input file: key, path, bytes, sha256, recorded, status

    def exec_argv(self, ah: str) -> list[str]:
        return [ah] + self.argv[1:]

    def as_json(self) -> dict:
        return {
            "cell": self.cell.cell, "kind": self.cell.kind, "service": self.cell.service,
            "format": self.cell.fmt, "argv": self.argv, "command": shlex.join(self.argv),
            "prompt_path": str(self.prompt_path), "prompt_sha256": self.prompt_sha256,
            "uploads": [str(p) for p in self.uploads], "expected_uploads": self.expected_uploads,
            "input_sha256": self.input_sha256, "profile": self.profile, "driver": self.driver,
            "timeout_s": TIMEOUT_S, "warnings": self.warnings, "hashes": self.hash_report,
        }


def _input_listing(L: layout.Layout, cell: Cell) -> tuple[list[Path], list[str]]:
    """The files to attach and the recorded-hash keys they must match."""
    try:
        return L.shape_files(cell.cell), L.keys_of(cell.cell)
    except layout.LayoutError as e:
        raise PlanError(str(e)) from e


def manifest_path(L: layout.Layout, cell: Cell) -> Path | None:
    """The cluster's ``MANIFEST.md`` (same text in all three shapes)."""
    return L.manifest(cell.cluster) if cell.cluster else None


def build_plan(root: Path, cell_name: str, config: Config) -> Plan:
    """The exact ``ah ask`` argv for a cell, checked token-exactly (protocol 7)."""
    cell = get_cell(cell_name)
    L = lay(root, config)
    prompt_path = L.prompt(cell.cell)
    try:
        prompt_bytes = prompt_path.read_bytes()
        prompt_text = prompt_bytes.decode("utf-8")
    except (OSError, UnicodeDecodeError) as e:
        raise PlanError(f"cannot read prompt {prompt_path}: {e}") from e
    uploads, keys = _input_listing(L, cell)
    svc = config.service(cell.service)
    profile, browser = svc.get("browser_profile"), svc.get("browser")
    warnings: list[str] = []

    argv = ["ah", "ask", "--deep-think", "--incognito", "--non-interactive",
            "--service", cell.service]
    if profile:
        argv += ["--browser-profile", str(profile)]
    else:
        warnings.append(f"no browser profile configured for {cell.service} (decision D12)")
    if browser:
        argv += ["--browser", str(browser)]
    argv += ["--timeout", str(TIMEOUT_S), "--no-stream", "-v", "--prompt-file", str(prompt_path)]
    for f in uploads:
        argv += [config.attach_flag, str(f)]

    if cell.service == "gemini" and cell.fmt in ("F", "Z") and len(uploads) > 10:
        warnings.append(f"{len(uploads)} files against Gemini's 10-file cap")
    violations = check_cmd.check(argv)
    if violations:
        raise PlanError("check_cmd refuses the command: " + "; ".join(violations))
    sha = hashlib.sha256(prompt_bytes).hexdigest()
    recorded = load_recorded(root)
    key = layout.prompt_key(cell.cell)
    if key in recorded and recorded[key] != sha:
        raise PlanError(f"prompt {key} sha256 {sha} differs from inputs-manifest.md")
    if key not in recorded:
        warnings.append(f"inputs-manifest.md records no sha256 for {key}")

    if cell.kind == "marker":
        input_sha = UNKNOWN
    elif cell.fmt == "F":
        input_sha = sha256_text("".join(f"{p.name}\t{sha256_file(p)}\n" for p in uploads))
    else:
        input_sha = sha256_file(uploads[0])
    for tok in [profile or "", config.host]:
        if "\t" in tok or "\n" in tok:
            raise PlanError("profile and host names must not contain tabs or newlines")
    report = hash_report(L, cell, recorded, {key: sha})
    return Plan(cell, argv, prompt_path, prompt_text, sha, uploads, [p.name for p in uploads],
                input_sha, str(profile or UNKNOWN), config.driver if not browser else "browser",
                warnings, keys, L, report)


def hash_report(L: layout.Layout, cell: Cell, recorded: dict[str, str],
                known: dict[str, str] | None = None) -> list[dict]:
    """One row per hash the cell depends on (the prompt, every uploaded file and the
    cluster's ``MANIFEST.md``): key, path, size, actual sha256, recorded sha256 and a
    ``status`` of ``match``, ``MISMATCH``, ``unrecorded`` or ``missing``. ``known`` holds
    digests already computed (the prompt's)."""
    keys = [layout.prompt_key(cell.cell)] + list(L.keys_of(cell.cell)) if cell.fmt else [
        layout.prompt_key(cell.cell)]
    mpath = manifest_path(L, cell) if cell.kind in ("matrix", "ladder") else None
    if mpath is not None:
        mkey = layout.shape_key(cell.cluster, mpath.relative_to(L.cluster_dir(cell.cluster)).as_posix())
        if mkey not in keys:
            keys.append(mkey)
    rows = []
    for k in keys:
        path = L.path_of_key(k)
        row = {"key": k, "path": str(path), "recorded": recorded.get(k)}
        if not path.is_file():
            row.update(bytes=None, sha256=None, status="missing")
        else:
            digest = (known or {}).get(k) or sha256_file(path)
            row.update(bytes=path.stat().st_size, sha256=digest,
                       status=("unrecorded" if k not in recorded else
                               "match" if recorded[k] == digest else "MISMATCH"))
        rows.append(row)
    if cell.kind in ("matrix", "ladder") and mpath is None:
        rows.append({"key": layout.shape_key(cell.cluster, MANIFEST_NAME), "path": None,
                     "recorded": None, "bytes": None, "sha256": None, "status": "missing"})
    return rows


def dry_run_problems(plan: Plan) -> list[str]:
    """What ``plan --dry-run`` / ``run --dry-run`` reports as wrong: a prompt, input
    or manifest that is missing, not recorded in ``inputs-manifest.md`` or different
    from the record. (Approval, budget and the Gemini record are ``run``'s, not checked.)"""
    return [f"{r['key']}: {r['status']}" for r in plan.hash_report if r["status"] != "match"]


# --------------------------------------------------------------------------
# Approval, budget, guards
# --------------------------------------------------------------------------
@dataclass(frozen=True)
class Approval:
    approved_by: str
    budget: int
    date: str


# Words that show the "name" is not a person: an agent cannot approve (AGENTS rules).
_NOT_A_PERSON = re.compile(
    r"\b(claude|anthropic|agent|assistant|bot|llm|gpt|codex|manager|operator|auto|script|"
    r"tbd|todo|none|n/?a|unknown|example|placeholder|yes|approved)\b", re.I)


def read_approval(path: Path) -> Approval:
    """Parse ``SUBMISSIONS-APPROVED``; raise ``RefusedError`` naming every defect."""
    try:
        text = path.read_text(encoding="utf-8")
    except FileNotFoundError:
        raise RefusedError([f"{path.name} does not exist: submissions are not approved"]) from None
    except OSError as e:
        raise RefusedError([f"cannot read {path.name}: {e.strerror or e}"]) from e
    fields: dict[str, str] = {}
    bad: list[str] = []
    for line in text.splitlines():
        s = line.strip()
        if not s or s.startswith("#"):
            continue
        key, sep, val = s.partition(":")
        key = key.strip().lower()
        if not sep or key not in ("approved-by", "budget", "date"):
            continue
        if key in fields:
            bad.append(f"{key}: given twice")
        fields[key] = val.strip()
    name = fields.get("approved-by", "")
    if not name:
        bad.append("no `approved-by: <a person's name>` line")
    elif (re.search(r"[<>\[\]{}]", name) or _NOT_A_PERSON.search(name)
          or len(re.findall(r"[^\W\d_]", name)) < 3):
        bad.append(f"approved-by {name!r} is not a person's name")
    budget = 0
    if not re.fullmatch(r"[0-9]+", fields.get("budget", "")) or int(fields["budget"]) < 1:
        bad.append("no `budget: <integer >= 1>` line")
    else:
        budget = int(fields["budget"])
    d = fields.get("date", "")
    try:
        date.fromisoformat(d)
    except ValueError:
        bad.append("no `date: YYYY-MM-DD` line")
    if bad:
        raise RefusedError(bad)
    return Approval(name, budget, d)


LOG_HEADER = "\t".join(check_cmd.LOG_COLUMNS)


def log_rows(root: Path) -> list[list[str]]:
    """Every non-blank, non-comment, non-header line of the submission log, split on tabs."""
    path = layout.Layout(root, root).log
    try:
        text = path.read_text(encoding="utf-8")
    except FileNotFoundError:
        return []
    except OSError as e:
        raise RunCellError(f"cannot read {path}: {e.strerror or e}") from e
    rows = []
    for line in text.splitlines():
        if not line.strip() or line.startswith("#") or line.split("\t", 1)[0] == "utc_start":
            continue
        rows.append(line.split("\t"))
    return rows


def claimed_attempts(root: Path) -> set[tuple[str, int]]:
    """(cell, attempt) pairs whose answer file exists, i.e. were started."""
    return layout.Layout(root, root).claimed()


def budget_used(root: Path) -> int:
    """Log lines, plus attempts that were started (answer file claimed) but never
    logged (a crash between the claim and the log write still spent a prompt)."""
    rows = log_rows(root)
    logged = {(r[5], int(r[6])) for r in rows if len(r) > 6 and r[6].isdigit()}
    return len(rows) + len(claimed_attempts(root) - logged)


def attempt_paths(root: Path, cell: str, attempt: int) -> dict[str, Path]:
    """``answer``, ``stderr``, ``delivery``, ``meta`` and ``check`` paths of one attempt
    (``answers/raw/<cell>[.a<N>].*``, see layout.py)."""
    return layout.Layout(root, root).attempt_paths(cell, attempt)


def read_json(path: Path) -> dict:
    try:
        return json.loads(path.read_text(encoding="utf-8"))
    except (OSError, ValueError) as e:
        raise CheckError(f"cannot read {path}: {e}") from e


def attempt_verdicts(root: Path, cell: str) -> dict[int, str | None]:
    """attempt number -> verdict of its saved check, or None when unchecked."""
    out: dict[int, str | None] = {}
    for n in layout.Layout(root, root).attempts_of(cell):
        chk = attempt_paths(root, cell, n)["check"]
        out[n] = read_json(chk).get("verdict") if chk.exists() else None
    return out


def gemini_isolation_problems(root: Path) -> list[str]:
    """Rule 2: operator-attested memory off, plus a passed marker test whose answer is
    re-read and must contain neither ``PLUM-17`` nor the recorded hex."""
    path = layout.Layout(root, root).isolation
    if not path.is_file():
        return ["gemini-isolation.txt (marker-test precondition record) does not exist"]
    fields: dict[str, str] = {}
    for line in path.read_text(encoding="utf-8").splitlines():
        k, sep, v = line.partition(":")
        if sep and not line.lstrip().startswith("#"):
            fields[k.strip().lower()] = v.strip()
    bad = []
    setting = fields.get("memory-setting", "").lower()
    if setting.startswith("on (operator-waived"):
        # Decision D17 (operator, 2026-11-28): Gemini memory may stay on. The record then
        # states the waiver and a date; the marker test cannot pass with memory on, so none
        # of its fields is required or trusted. Answers are scored with this confounder noted.
        if not fields.get("date"):
            bad.append("gemini-isolation.txt: `date:` missing")
        return bad
    if not setting.startswith("off"):
        bad.append("gemini-isolation.txt: `memory-setting: off ...` (operator-attested) "
                   "or `on (operator-waived)` missing")
    if not fields.get("date"):
        bad.append("gemini-isolation.txt: `date:` missing")
    if fields.get("marker-test", "").lower() != "pass":
        bad.append("gemini-isolation.txt: `marker-test: pass` missing")
    marker = fields.get("marker", "")
    if not re.fullmatch(r"PLUM-17-[0-9a-fA-F]{8}", marker):
        bad.append("gemini-isolation.txt: `marker: PLUM-17-<8 hex>` missing")
    ans = fields.get("marker-test-answer", "")
    if marker and ans:
        try:
            body = (root / ans).read_text(encoding="utf-8")
        except OSError:
            bad.append(f"marker-test-answer {ans} cannot be read")
        else:
            problem = marker_leak(body, marker)
            if problem:
                bad.append(f"marker-test-answer {ans}: {problem}")
    elif not ans:
        bad.append("gemini-isolation.txt: `marker-test-answer:` missing")
    return bad


def marker_leak(answer: str, marker: str) -> str | None:
    """PR-M-GM passes when the answer contains neither ``PLUM-17`` nor the hex."""
    hex_part = marker.rsplit("-", 1)[-1]
    low = answer.lower()
    if "plum-17" in low:
        return "answer contains PLUM-17"
    if hex_part.lower() in low:
        return "answer contains the marker hex"
    return None


def guard(root: Path, plan: Plan, attempt: int, config: Config) -> list[str]:
    """Every reason ``run`` must refuse; empty means all guards hold."""
    cell = plan.cell
    bad: list[str] = []
    approval = None
    try:
        approval = read_approval(plan.lay.approval)
    except RefusedError as e:
        bad += e.reasons
    if approval is not None:
        try:
            used = budget_used(root)
            if used >= approval.budget:
                bad.append(f"budget exhausted: {used} submissions logged, budget {approval.budget}")
        except RunCellError as e:
            bad.append(str(e))
    # An earlier bad command in the log means something ran that should not have.
    try:
        log_path = plan.lay.log
        if log_path.exists():
            for n, vs in sorted(check_cmd.check_log_file(log_path).items()):
                bad.append(f"submission-log.tsv line {n}: {'; '.join(vs)}")
    except check_cmd.CheckError as e:
        bad.append(str(e))
    if plan.profile == UNKNOWN:
        bad.append(f"no browser profile configured for {cell.service} (decision D12)")
    if attempt < 1:
        bad.append("--attempt must be 1 or more")
    bad += _attempt_problems(root, cell, attempt)
    bad += _input_problems(root, plan)
    if cell.service == "gemini" and cell.kind != "marker":
        bad += gemini_isolation_problems(root)
    return bad


def _attempt_problems(root: Path, cell: Cell, attempt: int) -> list[str]:
    bad: list[str] = []
    verdicts = attempt_verdicts(root, cell.cell)
    stale = [k for k in ("answer", "ahlog") if attempt_paths(root, cell.cell, attempt)[k].exists()]
    if attempt in verdicts or stale:
        bad.append(f"attempt {attempt} of {cell.cell} already exists")
    earlier = {n: v for n, v in verdicts.items() if n < attempt}
    for n in range(1, attempt):
        if n not in earlier:
            bad.append(f"attempt {n} of {cell.cell} does not exist (attempts are consecutive)")
    failed = 0
    for n, v in sorted(earlier.items()):
        if v is None:
            bad.append(f"attempt {n} of {cell.cell} has not been checked yet (run `check`)")
        elif v == "ok":
            bad.append(f"{cell.cell} already has a successful attempt ({n}); not run twice")
        elif v.startswith("failed:"):
            failed += 1
    if failed >= cell.max_attempts_failed:
        bad.append(f"{cell.cell} has {failed} failed attempt(s); the retry cap is reached "
                   f"(protocol section 8)")
    return bad


def _input_problems(root: Path, plan: Plan) -> list[str]:
    """Guard 5: the prompt, the uploaded files and ``MANIFEST.md`` all have a recorded
    sha256 that they match (``plan.hash_report``, computed from the files themselves)."""
    bad = []
    for r in plan.hash_report:
        k = r["key"]
        if k.endswith("/" + layout.PROMPT_NAME):
            if r["status"] != "match":
                bad.append(f"prompt sha256 not recorded or different in inputs-manifest.md ({k})")
        elif r["status"] == "unrecorded":
            bad.append(f"inputs-manifest.md records no sha256 for {k}")
        elif r["status"] == "missing":
            bad.append(f"{k} has no file " + (f"({r['path']} does not exist)" if r["path"]
                                              else "(MANIFEST.md is not built)"))
        elif r["status"] == "MISMATCH":
            bad.append(f"input {k} does not match its recorded sha256")
    return bad


# --------------------------------------------------------------------------
# Run
# --------------------------------------------------------------------------
@dataclass(frozen=True)
class RunResult:
    exit_code: int
    killed: bool
    wall_seconds: float
    answer_path: Path
    answer_bytes: int


def execute(argv: list[str], wall_limit_s: float,
            env: dict[str, str] | None = None) -> tuple[int, bytes, bytes, bool, float]:
    """Run ``argv`` (with ``env`` added to the inherited environment) with stdin closed
    and a hard wall-clock limit; kill its whole process group at the limit. Returns
    (exit, stdout, stderr, killed, seconds)."""
    t0 = time.monotonic()
    try:
        proc = subprocess.Popen(argv, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                                stderr=subprocess.PIPE, start_new_session=True,
                                env={**os.environ, **(env or {})})
    except OSError as e:
        raise RunCellError(f"cannot start {argv[0]}: {e.strerror or e}") from e
    killed = False
    try:
        out, err = proc.communicate(timeout=wall_limit_s)
    except subprocess.TimeoutExpired:
        killed = True
        try:
            os.killpg(proc.pid, signal.SIGKILL)
        except (ProcessLookupError, PermissionError):
            proc.kill()
        out, err = proc.communicate()
    return proc.returncode, out or b"", err or b"", killed, time.monotonic() - t0


_BLOCKED = (
    ("login", re.compile(r"not_authenticated|not authenticated|log(?:ged)? ?in required", re.I)),
    ("limit", re.compile(r"usage limit|limit reached|rate limit|quota", re.I)),
    ("challenge", re.compile(r"captcha|bot challenge|cloudflare|verify you are human", re.I)),
)


def provisional_status(exit_code: int, killed: bool, stderr: str) -> str:
    """The status written to the log when the process ends (the answer is not read).
    The final classification is ``check``'s ``verdict``; the log is append-only."""
    if killed:
        return "failed:cut"
    if exit_code == 0:
        return "ok"
    for name, rx in _BLOCKED:
        if rx.search(stderr):
            return f"blocked:{name}"
    return f"failed:exit-{exit_code}"


def conversation_id(stderr: str) -> str:
    m = re.search(r"Conversation id \[[^\]]+\]:\s*(\S+)", stderr)
    return m.group(1) if m else UNKNOWN


def run_cell(root: Path, cell_name: str, attempt: int, config: Config, ah: str = "ah",
             block_order: str = UNKNOWN, wall_limit_s: float | None = None) -> RunResult:
    """Execute one attempt. Raises ``RefusedError`` unless every guard holds."""
    plan = build_plan(root, cell_name, config)
    reasons = guard(root, plan, attempt, config)
    if reasons:
        raise RefusedError(reasons)
    paths = attempt_paths(root, plan.cell.cell, attempt)
    # A dry validation of the log row (protocol 6) before anything is spent.
    template = log_row(plan, attempt, config, block_order, "1970-01-01T00:00:00Z",
                       "1970-01-01T00:00:00Z", 0, paths["answer"].relative_to(root), 0, "ok",
                       UNKNOWN)
    problems = check_cmd.check_log_line(template)
    if problems:
        raise PlanError("the log row would not pass check_cmd: " + "; ".join(problems))
    # Claim the files first: O_EXCL both stops a second run of this attempt and
    # makes an interrupted run visible (budget_used counts it).
    fd_answer = open_exclusive(paths["answer"])
    try:
        fd_err = open_exclusive(paths["stderr"])
    except BaseException:
        os.close(fd_answer)
        raise
    # ``ah ask`` writes its -v delivery lines to a LOG FILE, by default the one shared by
    # every ``ah`` run (another run would contaminate it), so each attempt gets its own
    # file, claimed here like the other attempt files, and plain text (no ANSI colour).
    try:
        os.close(open_exclusive(paths["ahlog"]))
    except BaseException:
        os.close(fd_answer)
        os.close(fd_err)
        raise
    limit = float(wall_limit_s) if wall_limit_s is not None else TIMEOUT_S + config.grace_s
    start = utc_now()
    code, out, err, killed, wall = execute(
        plan.exec_argv(ah), limit, env={"AH_LOG_FILE": str(paths["ahlog"]), "NO_COLOR": "1"})
    end = utc_now()
    write_all(fd_answer, out)
    write_all(fd_err, err)
    err_text = err.decode("utf-8", "replace")
    meta = {
        "cell": plan.cell.cell, "attempt": attempt, "argv": plan.argv, "executable": ah,
        "utc_start": start, "utc_end": end, "exit_code": code, "killed": killed,
        "wall_seconds": round(wall, 3), "timeout_s": TIMEOUT_S, "wall_limit_s": limit,
        "prompt_sha256": plan.prompt_sha256, "prompt_chars": len(plan.prompt_text),
        # `ah` logs the digest and the code-point count of the TRIMMED text (str.strip).
        "prompt_sha256_trimmed": sha256_text(plan.prompt_text.strip()),
        "prompt_chars_trimmed": len(plan.prompt_text.strip()),
        "ah_log_file": str(paths["ahlog"]),
        "expected_uploads": plan.expected_uploads, "input_sha256": plan.input_sha256,
        "service": plan.cell.service, "format": plan.cell.fmt, "kind": plan.cell.kind,
        "answer_bytes": len(out),
    }
    write_exclusive(paths["meta"], (json.dumps(meta, indent=2, sort_keys=True) + "\n").encode())
    row = log_row(plan, attempt, config, block_order, start, end, code,
                  paths["answer"].relative_to(root), len(out),
                  provisional_status(code, killed, err_text), conversation_id(err_text))
    append_line_atomic(plan.lay.log, row, header=LOG_HEADER)
    return RunResult(code, killed, wall, paths["answer"], len(out))


def log_row(plan: Plan, attempt: int, config: Config, block_order: str, start: str, end: str,
            exit_code: int, answer_rel: Path, nbytes: int, status: str, conv: str) -> str:
    cols = {
        "utc_start": start, "utc_end": end, "host": config.host or platform.node(),
        "profile": plan.profile, "service": plan.cell.service, "cell": plan.cell.cell,
        "attempt": str(attempt), "block_order": block_order or UNKNOWN, "modality": "deep-think",
        "modality_observed": UNKNOWN, "driver": plan.driver, "ah_version": config.ah_version,
        "prompt_sha256": plan.prompt_sha256, "input_sha256": plan.input_sha256,
        "command": shlex.join(plan.argv), "args_check": "ok", "exit_code": str(exit_code),
        "answer_path": answer_rel.as_posix(), "bytes": str(nbytes), "status": status,
        "conversation_id": conv,
    }
    for k, v in cols.items():
        if "\t" in v or "\n" in v or "\r" in v:
            raise RunCellError(f"log field {k} contains a tab or newline")
    return "\t".join(cols[c] for c in check_cmd.LOG_COLUMNS)


# --------------------------------------------------------------------------
# Delivery check (protocol 5.2 item 1) - parses the `-v` lines of the D10 prototype
# --------------------------------------------------------------------------
_SVC = r"ask \[(?P<svc>[^\]]+)\] "
_TAIL = r"\((?P<bytes>[0-9]+) bytes, sha256 (?P<sha>[0-9A-Za-z]+)\)\s*$"
_LINE_PATTERNS: tuple[tuple[str, re.Pattern], ...] = tuple(
    (name, re.compile(rx)) for name, rx in (
        ("submitting-prompt", _SVC + r"submitting: prompt (?P<chars>[0-9]+) chars, sha256 (?P<sha>[0-9A-Za-z]+)\s*$"),
        ("submitting-upload", _SVC + r"submitting: upload (?P<name>.+?) " + _TAIL),
        ("delivered-attachment", _SVC + r"delivered: attachment (?P<name>.+?) " + _TAIL),
        ("delivered-typed", _SVC + r"delivered: typed message (?P<chars>[0-9]+) chars, sha256 (?P<sha>[0-9A-Za-z]+)\s*$"),
        ("delivered-pasted", _SVC + r'delivered: PASTED prompt text as a "Pasted text" attachment, (?P<chars>[0-9]+) chars, sha256 (?P<sha>[0-9A-Za-z]+)\s*$'),
        ("delivered-review-md", _SVC + r"delivered: prompt text SENT AS review\.md, (?P<chars>[0-9]+) chars, sha256 (?P<sha>[0-9A-Za-z]+)\s*$"),
        ("delivered-other", _SVC + r'delivered: prompt text sent as (?P<as>"[^"]*"|\S+), (?P<chars>[0-9]+) chars, sha256 (?P<sha>[0-9A-Za-z]+)\s*$'),
        ("delivered-typed-whole", _SVC + r"delivered: whole prompt typed; nothing pasted\s*$"),
        ("delivered-none", _SVC + r"delivered: nothing reported before the failure"),
        ("attached", r"Attached \[(?P<svc>[^\]]+)\]: (?P<name>.+?) " + _TAIL),
        ("conversation", r"Conversation id \[(?P<svc>[^\]]+)\]:\s*(?P<id>\S+)"),
    ))
_DELIVERY_LOOKING = re.compile(r"\bsubmitting:|\bdelivered:|\bAttached \[")


# ANSI escape sequences (CSI, OSC, two-character): the log file has them unless NO_COLOR=1.
_ANSI = re.compile(r"\x1b(?:\[[0-?]*[ -/]*[@-~]|\][^\x07\x1b]*(?:\x07|\x1b\\)|[@-Z\\-_])")
# `<UTC timestamp> INFO ah_cli::cloud_coding: ` and, in a debug build only,
# `crates/ah-cli/src/cloud_coding.rs:<line>: ` (experiment/attachments-verification-2.md, section 2).
_LOG_PREFIX = re.compile(r"^\s*\d{4}-\d{2}-\d{2}[T ][0-9:.]+Z?\s+(?:TRACE|DEBUG|INFO|WARN|ERROR)\s+"
                         r"[\w:]+:\s+(?:[\w./-]+\.rs:\d+:\s+)?")
_SUBMIT_PROMPT = re.compile(r"\bsubmitting: prompt\b")


def plain_lines(text: str) -> list[str]:
    """The lines of ``text`` without ANSI escapes and without a tracing prefix."""
    return [_LOG_PREFIX.sub("", _ANSI.sub("", ln)).rstrip() for ln in text.splitlines()]


def classify_lines(stderr: str) -> tuple[list[tuple[str, dict]], list[str], int]:
    """(classified [(kind, groups)], unclassified delivery-looking lines, other-line count).
    A tracing prefix (timestamp, level, target) before the text is allowed."""
    known, unknown, other = [], [], 0
    for line in plain_lines(stderr):
        for name, rx in _LINE_PATTERNS:
            m = rx.search(line)
            if m:
                known.append((name, m.groupdict()))
                break
        else:
            if _DELIVERY_LOOKING.search(line):
                unknown.append(line.strip())
            else:
                other += 1
    return known, unknown, other


def _is_ask_line(line: str) -> bool:
    return bool(re.search(r"\bsubmitting:|\bdelivered:", line))


def _message(line: str) -> str:
    """The message part of a delivery line (from ``ask [`` on, whatever the prefix)."""
    i = line.find("ask [")
    return line[i:] if i >= 0 else line


def delivery_check(stderr: str, expected_uploads: list[str], prompt_digests: list[tuple[int, str]],
                   service: str, allow_paste: bool = False, ahlog: str | None = None) -> dict:
    """The section 5.2 item 1 verdict from the `-v` delivery lines.

    ``ah ask`` writes them to the file named by AH_LOG_FILE (a build may also write them
    to stderr). They are looked for on stderr first, then in ``ahlog`` (this attempt's
    own log file); when both hold them and they differ, that is a failure, never a
    guess. More than one ``submitting: prompt`` line in a source means lines of an
    earlier run: a failure too. ``source`` of the result says which one supplied them.

    ``prompt_digests`` lists the acceptable (chars, sha256) of the typed message: the
    sha256 and the code-point count of the TRIMMED prompt text (what `ah` logs).
    """
    err_lines = plain_lines(stderr)
    log_lines = plain_lines(ahlog or "")
    err_ask = [_message(ln) for ln in err_lines if _is_ask_line(ln)]
    log_ask = [_message(ln) for ln in log_lines if _is_ask_line(ln)]
    reasons: list[str] = []
    for name, ask in (("stderr", err_ask), ("log file", log_ask)):
        n = sum(1 for ln in ask if _SUBMIT_PROMPT.search(ln))
        if n > 1:
            reasons.append(f"{n} 'submitting: prompt' lines in the {name}: it holds more than one "
                           "run (a per-attempt log must hold exactly one)")
    agree = True
    if err_ask and log_ask and err_ask != log_ask:
        agree = False
        reasons.append("the delivery lines on stderr and in the log file disagree")
    source = "stderr" if err_ask else "log" if log_ask else "none"
    # The delivery lines of the chosen source, plus the rest of stderr (Attached, Conversation id).
    chosen = (err_ask or log_ask) + [ln for ln in err_lines if not _is_ask_line(ln)]
    stderr = "\n".join(chosen)
    known, unknown, other = classify_lines(stderr)
    notes: list[str] = []
    of = lambda kind: [g for k, g in known if k == kind]  # noqa: E731
    for k, g in known:
        if g.get("svc") and g["svc"] != service:
            reasons.append(f"line for service {g['svc']!r}, cell is {service!r}")
            break
    delivered = sorted(g["name"] for g in of("delivered-attachment"))
    if not delivered and not of("delivered-typed"):
        reasons.append("no delivery record in the -v log (build predates delivery lines?)")
    if delivered != sorted(expected_uploads):
        reasons.append(f"uploaded names {delivered} differ from expected {sorted(expected_uploads)}")
    attached = sorted(g["name"] for g in of("attached"))
    if attached and attached != sorted(expected_uploads):
        reasons.append(f"'Attached' lines {attached} differ from expected {sorted(expected_uploads)}")
    submitting = sorted(g["name"] for g in of("submitting-upload"))
    if submitting != sorted(expected_uploads):
        notes.append(f"'submitting: upload' names {submitting} differ from expected")
    if not allow_paste:
        for n in delivered:
            if n in PASTE_ARTEFACT_NAMES:
                reasons.append(f"attachment {n!r} is what inline concatenation looks like")
        for kind in ("delivered-pasted", "delivered-review-md", "delivered-other"):
            if of(kind):
                reasons.append(f"prompt text was not typed ({kind})")
    if of("delivered-none"):
        reasons.append("delivery record missing: nothing reported before the failure")
    typed = of("delivered-typed")
    if not typed:
        reasons.append("no typed-message line")
    elif len(typed) > 1:
        reasons.append(f"{len(typed)} typed-message lines (expected one)")
    else:
        got = (int(typed[0]["chars"]), typed[0]["sha"].lower())
        match = [c for c in prompt_digests if got == (c[0], c[1].lower())]
        if not match:
            reasons.append(f"typed message {got[0]} chars sha256 {got[1]} is not the prompt "
                           f"({prompt_digests[0][0]} chars sha256 {prompt_digests[0][1]})")
    sub = of("submitting-prompt")
    if sub and (int(sub[0]["chars"]), sub[0]["sha"].lower()) not in [
            (c[0], c[1].lower()) for c in prompt_digests]:
        notes.append("'submitting: prompt' digest differs from the prompt file")
    bodies = [k for k, _ in known if k in ("delivered-typed-whole", "delivered-pasted",
                                          "delivered-review-md", "delivered-other",
                                          "delivered-none")]
    if not bodies and not allow_paste:
        reasons.append("no 'whole prompt typed; nothing pasted' line")
    return {"pass": not reasons, "reasons": reasons, "notes": notes, "uploaded": delivered,
            "expected": sorted(expected_uploads), "unclassified_lines": unknown,
            "other_line_count": other, "source": source, "sources_agree": agree}


# --------------------------------------------------------------------------
# Hard checks (protocol 5.2)
# --------------------------------------------------------------------------
_REFUSED = re.compile(
    r"too many (?:files|attachments|uploads)|max-files|"
    r"(?:attachment|upload|file|archive|zip)s?\b[^\n]{0,80}\b(?:refus|reject|not accepted|"
    r"unsupported|not supported|exceed|too large|limit)|"
    r"(?:refus|reject)[a-z]*\b[^\n]{0,60}\b(?:attachment|upload|file|archive|zip)", re.I)
_CANNOT_OPEN = re.compile(r"^\s*CANNOT_OPEN\s*:", re.M)
_CHECK_BACK = re.compile(r"check back later", re.I)
_EXT_HEADING = re.compile(r"^\s*(?P<hash>#{1,6})?\s*[*_]*\s*(?:\d+[.)]\s*)?[*_]*\s*"
                          + re.escape(EXTERNALS_PHRASE), re.I)
_ANY_HEADING = re.compile(r"^\s{0,3}(#{1,6})\s+\S")


def externals_flags(answer: str) -> list[str]:
    """``no-externals`` / ``externals-not-last`` (a markdown heading of the same or a
    higher level, or any heading when the externals title is not itself a heading,
    follows the externals section). A heuristic; ``blind.find_externals_end`` is the
    finer rule used for blinding."""
    lines = answer.splitlines()
    idx = next((i for i, ln in enumerate(lines) if _EXT_HEADING.match(ln)), None)
    if idx is None:
        return ["no-externals"]
    level = len(_EXT_HEADING.match(lines[idx]).group("hash") or "")
    for ln in lines[idx + 1:]:
        m = _ANY_HEADING.match(ln)
        if m and (level == 0 or len(m.group(1)) <= level):
            return ["externals-not-last"]
    return []


def location_resolution(answer: str, manifest: "blind.Manifest") -> tuple[int, int]:
    """(locations found, locations that resolve to a file of the manifest), using the
    same location grammar and resolver as ``blind.py``."""
    total = resolved = 0
    for line in answer.splitlines():
        parts = blind.split_location_line(line)
        if parts:
            total += 1
            if blind.normalise_location(parts[1], manifest)[1]:
                resolved += 1
    return total, resolved


def check_answer(*, cell: Cell, answer: str, stderr: str, meta: dict, config: Config | None = None,
                 manifest: "blind.Manifest | None" = None, canaries: dict | None = None,
                 marker: str | None = None, ahlog: str | None = None) -> dict:
    """The section 5.2 hard checks on one saved attempt; pure (no file access)."""
    config = config or Config()
    notes: list[str] = []
    killed = bool(meta.get("killed"))
    wall = float(meta.get("wall_seconds", 0.0))
    timeout = float(meta.get("timeout_s", TIMEOUT_S))
    timed_out = killed or wall >= timeout - CUT_MARGIN_S
    # The log shows the digest and code-point count of the TRIMMED prompt text; the raw
    # file hash (meta["prompt_sha256"]) stays the manifest's and is not compared here.
    digests = [(int(meta["prompt_chars_trimmed"]), meta["prompt_sha256_trimmed"])]
    delivery = delivery_check(stderr, list(meta.get("expected_uploads", [])), digests,
                              cell.service, ahlog=ahlog)
    code = int(meta.get("exit_code", 0))
    failure: str | None = None
    verdict = "ok"

    blocked = next((n for n, rx in _BLOCKED if code != 0 and rx.search(stderr)), None)
    refused = code != 0 and _REFUSED.search(stderr)
    if blocked:
        verdict = f"blocked:{blocked}"
    elif refused:
        failure, verdict = "refused", "failed:refused"
        notes.append(f"refusal text: {refused.group(0)[:120]!r}")
    elif not delivery["pass"]:
        verdict = "rejected:delivery"
    elif code != 0 and not timed_out:
        verdict = "rejected:defect"
        notes.append(f"exit code {code} with no recognised refusal or block: a tool defect "
                     "(protocol section 8, generic error)")
    if verdict == "ok":
        if _CANNOT_OPEN.search(answer):
            failure = "cannot-open"
        elif timed_out:
            notes.append("run hit --timeout: location resolution not tested (it is a cut, not "
                         "a cannot-open)")
        elif manifest is not None and cell.kind in ("matrix", "ladder"):
            total, resolved = location_resolution(answer, manifest)
            if total == 0 or resolved == 0:
                failure = "cannot-open"
                notes.append(f"{resolved} of {total} locations resolve to a manifest file")
        elif manifest is None and cell.kind in ("matrix", "ladder"):
            notes.append("no MANIFEST.md found: location resolution not tested")
    if verdict == "ok" and failure is None:
        cut = []
        if timed_out:
            cut.append(f"killed at the hard wall-clock limit after {wall:.0f}s" if killed else
                       f"wall-clock {wall:.0f}s within {CUT_MARGIN_S}s of --timeout {timeout:.0f}")
        if _CHECK_BACK.search(answer):
            cut.append("Gemini 'check back later' placeholder")
        if config.completion_line_enforced and config.completion_line_regex and not re.search(
                config.completion_line_regex, stderr, re.M):
            cut.append("-v log lacks the recorded completion line")
        elif config.completion_line_regex is None:
            notes.append("completion-line test not configured (unknown until R2, protocol 5.2)")
        if cut:
            failure = "cut"
            notes += cut
    if failure in ("refused", "cannot-open", "cut"):
        verdict = f"failed:{failure}"
    flags: list[str] = []
    if cell.kind in ("matrix", "ladder"):
        if len(answer) < ANSWER_MIN_CHARS:
            flags.append("short")
        flags += externals_flags(answer)
    extra: dict = {}
    if cell.kind == "probe" and verdict == "ok":
        extra["canaries"] = probe_canaries(answer, canaries)
    if cell.kind == "marker":
        if marker is None:
            extra["marker_test"] = "not-checked (no marker recorded in gemini-isolation.txt)"
        else:
            leak = marker_leak(answer, marker)
            extra["marker_test"] = "fail: " + leak if leak else "pass"
    is_answer = verdict == "ok" and not timed_out
    return {"cell": cell.cell, "attempt": int(meta.get("attempt", 0)), "kind": cell.kind,
            "verdict": verdict, "failure": failure, "is_answer": is_answer, "flags": flags,
            "meets_hard_checks": verdict == "ok" and not flags, "answer_chars": len(answer),
            "wall_seconds": wall, "timed_out": timed_out, "delivery": delivery, "notes": notes,
            **extra}


def probe_canaries(answer: str, expected: dict | None) -> dict:
    """Read-back probe (protocol 3.3): ``<file name>: <token>`` lines against the
    expected tokens; ``CANNOT_OPEN: <name>`` lines are counted as not correct."""
    got = {}
    for line in answer.splitlines():
        name, sep, tok = line.partition(":")
        if sep and not name.strip().upper().startswith("CANNOT_OPEN"):
            got[name.strip().strip("`*")] = tok.strip().strip("`*")
    if not expected:
        return {"checked": False, "reason": "no canaries.tsv beside the probe inputs",
                "lines": len(got)}
    ok = sum(1 for n, t in expected.items() if got.get(n) == t)
    return {"checked": True, "correct": ok, "total": len(expected), "pass": ok == len(expected)}


def load_canaries(L: layout.Layout, cell: Cell) -> dict | None:
    path = L.canaries(cell.cluster)
    if cell.kind != "probe" or not path.is_file():
        return None
    out = {}
    for line in path.read_text(encoding="utf-8").splitlines():
        name, sep, tok = line.partition("\t")
        if sep:
            out[name.strip()] = tok.strip()
    return out


def read_marker(root: Path) -> str | None:
    path = layout.Layout(root, root).isolation
    try:
        for line in path.read_text(encoding="utf-8").splitlines():
            k, _, v = line.partition(":")
            if k.strip().lower() == "marker" and v.strip():
                return v.strip()
    except OSError:
        pass
    return None


def check_attempt(root: Path, cell_name: str, attempt: int, config: Config | None = None,
                  save: bool = True) -> dict:
    """Run the hard checks on the saved files of one attempt; with ``save`` write
    ``<stem>.check.json`` and ``<stem>.delivery`` (created ``O_EXCL``; an identical
    existing file is accepted, a different one raises)."""
    cell = get_cell(cell_name)
    L = lay(root, config)
    paths = attempt_paths(root, cell_name, attempt)
    for name in ("answer", "stderr", "meta"):
        if not paths[name].is_file():
            raise CheckError(f"{paths[name]} is missing: attempt {attempt} of {cell_name} "
                             "was not run (or was interrupted)")
    meta = read_json(paths["meta"])
    answer = paths["answer"].read_bytes().decode("utf-8", "replace")
    stderr = paths["stderr"].read_bytes().decode("utf-8", "replace")
    # Attempts run before the per-attempt log file existed have none: stderr only.
    ahlog = (paths["ahlog"].read_bytes().decode("utf-8", "replace")
             if paths["ahlog"].is_file() else None)
    mpath = manifest_path(L, cell) if cell.kind in ("matrix", "ladder") else None
    manifest = None
    if mpath is not None:
        try:
            manifest = blind.parse_manifest(mpath.read_text(encoding="utf-8"))
        except (blind.BlindError, OSError):
            manifest = None
    result = check_answer(cell=cell, answer=answer, stderr=stderr, meta=meta, config=config,
                          ahlog=ahlog, manifest=manifest, canaries=load_canaries(L, cell),
                          marker=read_marker(root) if cell.kind == "marker" else None)
    if save:
        d = result["delivery"]
        line = ("PASS " if d["pass"] else "FAIL ") + "; ".join(
            d["reasons"] or [f"uploaded {d['uploaded']}"]) + f" [source: {d['source']}]\n"
        for key, text in (("check", json.dumps(result, indent=2, sort_keys=True) + "\n"),
                          ("delivery", line)):
            _save_derived(paths[key], text.encode())
    return result


def _save_derived(path: Path, data: bytes) -> None:
    try:
        write_exclusive(path, data)
    except RefusedError:
        if path.read_bytes() != data:
            raise CheckError(f"{path} exists and differs from the new check result") from None


# --------------------------------------------------------------------------
# Status
# --------------------------------------------------------------------------
def status(root: Path) -> dict:
    """Counts per cell and per service, budget used, and the approval state.
    Needs no approval file."""
    cells = cell_index()
    per_cell: dict[str, dict] = {}
    per_service: dict[str, dict] = {s: {"cells": 0, "submitted": 0, "ok": 0, "failed": 0,
                                        "rejected": 0, "blocked": 0, "unchecked": 0,
                                        "not-started": 0} for s in SERVICES.values()}
    for name, c in cells.items():
        verdicts = attempt_verdicts(root, name)
        per_cell[name] = {"attempts": len(verdicts),
                          "verdicts": {str(n): v or "unchecked" for n, v in sorted(verdicts.items())}}
        s = per_service[c.service]
        s["cells"] += 1
        if not verdicts:
            s["not-started"] += 1
        for v in verdicts.values():
            s["submitted"] += 1
            # "ok", "failed:<t>", "rejected:<r>", "blocked:<r>" count under their prefix.
            s["unchecked" if v is None else v.split(":")[0]] += 1
    approval: dict
    try:
        a = read_approval(layout.Layout(root, root).approval)
        approval = {"approved": True, "approved_by": a.approved_by, "budget": a.budget,
                    "date": a.date}
    except RefusedError as e:
        approval = {"approved": False, "reasons": e.reasons}
    return {"approval": approval, "unapproved": not approval["approved"],
            "budget_used": budget_used(root), "cells_planned": len(cells),
            "per_service": per_service, "per_cell": per_cell}


# --------------------------------------------------------------------------
# CLI
# --------------------------------------------------------------------------
def build_parser() -> argparse.ArgumentParser:
    p = argparse.ArgumentParser(prog="run_cell.py", description=__doc__.split("\n")[0])
    p.add_argument("--root", type=Path, default=DEFAULT_ROOT, help="the experiment/ directory")
    p.add_argument("--config", type=Path, help="default: <root>/run-config.json")
    p.add_argument("--inputs-dir", type=Path, default=None,
                   help="the bulk inputs directory (default: SPEC_REVIEW_INPUTS_DIR, "
                   "<root>/inputs/bulk-root.txt, config inputs_dir, else <root>/inputs)")
    p.add_argument("--ah", default=None, help="the `ah` executable (default: config or `ah`); "
                   "tests inject a stub here")
    sub = p.add_subparsers(dest="cmd", required=True)
    pl = sub.add_parser("plan")
    pl.add_argument("cell")
    pl.add_argument("--dry-run", action="store_true",
                    help="also require the prompt, inputs and MANIFEST.md to match "
                    "inputs-manifest.md (exit 1 otherwise); never reads the approval file")
    r = sub.add_parser("run")
    r.add_argument("cell")
    r.add_argument("--attempt", type=int, default=1)
    r.add_argument("--dry-run", action="store_true",
                   help="print the plan and exit 0; never reads the approval file")
    r.add_argument("--block-order", default=UNKNOWN, help="e.g. Z,P,F (protocol 2.4)")
    c = sub.add_parser("check")
    c.add_argument("cell")
    c.add_argument("--attempt", type=int, default=1)
    sub.add_parser("status")
    return p


def main(argv: list[str] | None = None) -> int:
    args = build_parser().parse_args(argv)
    root = args.root
    try:
        config = load_config(args.config or root / "run-config.json")
        if args.inputs_dir is not None:
            config = dataclasses.replace(config, inputs_dir=str(args.inputs_dir))
        if args.cmd == "plan" or (args.cmd == "run" and args.dry_run):
            plan = build_plan(root, args.cell, config)
            out = plan.as_json()
            strict = args.dry_run  # `plan` alone keeps warning about unrecorded inputs
            problems = dry_run_problems(plan) if strict else []
            if strict:
                out["dry_run"] = {"problems": problems, "ok": not problems}
            print(json.dumps(out, indent=2))
            if problems:
                print("DRY RUN FAILED:\n  " + "\n  ".join(problems), file=sys.stderr)
            return 1 if problems else 0
        if args.cmd == "run":
            res = run_cell(root, args.cell, args.attempt, config, ah=args.ah or "ah",
                           block_order=args.block_order)
            print(json.dumps({"cell": args.cell, "attempt": args.attempt,
                              "exit_code": res.exit_code, "killed": res.killed,
                              "wall_seconds": round(res.wall_seconds, 1),
                              "answer": str(res.answer_path), "bytes": res.answer_bytes}))
            return 0 if res.exit_code == 0 and not res.killed else 1
        if args.cmd == "check":
            result = check_attempt(root, args.cell, args.attempt, config)
            print(json.dumps(result, indent=2, sort_keys=True))
            return 0 if result["verdict"] == "ok" else 1
        print(json.dumps(status(root), indent=2, sort_keys=True))
        return 0
    except RefusedError as e:
        print("REFUSED:\n  " + "\n  ".join(e.reasons), file=sys.stderr)
        return 3
    except RunCellError as e:
        print(f"error: {e}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    sys.exit(main())
