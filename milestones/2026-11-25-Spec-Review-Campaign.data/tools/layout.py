#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# cspell:ignore runquota sha256sum ahlog
# cspell:ignore fdir regenerable strerror
"""The ONE file layout of the spec-review experiment (protocol 3.3, 6, 7).

``run_cell.py``, ``blind.py``, ``planted.py`` and ``build_inputs.py`` all map a
cell id to paths through this module, so that no two tools can disagree about
where a prompt, an input or an answer lives. Standard library only; every
function raises ``LayoutError`` instead of exiting.

Everything is relative to ``root`` (the ``experiment/`` directory)::

    inputs/<cell>/prompt.txt           the typed message of ONE cell (small, committed)
    inputs/bulk-root.txt               one line: the bulk directory (written by build_inputs.py)
    inputs/planted-manifest.json       hashes of the planted RS copy, no defect text (planted.py)
    inputs-manifest.md                 recorded sha256 of every prompt and input shape
    <bulk>/<cluster>/packed.md         shape P    (one file; MANIFEST.md first)
    <bulk>/<cluster>/archive.zip       shape Z    (flat names, MANIFEST.md first)
    <bulk>/<cluster>/files/<flat>      shape F    (flat names; MANIFEST.md among them)
    <bulk>/<cluster>/MANIFEST.md       ladder rungs only (they have only a packed shape)
    <bulk>/<probe>/canaries.tsv        ``name<TAB>token``; read by ``check``, never uploaded
    answers/raw/<cell>.md              stdout of attempt 1 (protocol section 6)
    answers/raw/<cell>.a<N>.md         stdout of attempt N >= 2 (protocol: ``.a2.md``)
    answers/raw/<stem>.stderr          the ``-v`` log
    answers/raw/<stem>.delivery        the section 5.2 item 1 line
    answers/raw/<stem>.ahlog           the per-attempt AH_LOG_FILE of `ah` (its -v delivery lines)
    answers/raw/<stem>.meta.json       argv, timings, prompt digests (tool sidecar)
    answers/raw/<stem>.check.json      the section 5.2 hard checks (tool sidecar)
    submission-log.tsv                 section 6, 21 columns, append-only
    SUBMISSIONS-APPROVED, run-config.json, gemini-isolation.txt

``<bulk>`` is where the large inputs live. They hold private specifications and
are regenerable, so they are not committed (protocol 3.3). It is chosen by, in
order: the ``inputs_dir`` argument, the environment variable
``SPEC_REVIEW_INPUTS_DIR``, the one-line file ``inputs/bulk-root.txt`` (written
by ``build_inputs.py``) and finally ``<root>/inputs`` itself (cluster
directories then sit beside the cell directories; the names cannot collide,
cell ids hold three hyphens).

Decisions this module settles (``PROTOCOL-GAPS-2.md`` items 1, 2, 3, 16):

* Answers use the protocol's ``answers/raw/<cell>[.a<N>].md`` plus sidecars,
  which is also what ``blind.py`` already names (``parse_cell`` accepts the
  ``.a<N>`` suffix). The harness's per-attempt directory is retired.
* Recorded hashes are ``sha256sum`` lines ``<sha256>  <key>`` with ONE digest
  and ONE key per line; keys are ``<cluster>/packed.md``,
  ``<cluster>/archive.zip``, ``<cluster>/files/<name>``,
  ``<cluster>/MANIFEST.md`` and ``<cell>/prompt.txt``.
* One upload flag, ``UPLOAD_FLAG``, for every shape (P, F and Z are all native
  uploads; ``--attach-file`` is the text-concatenating alias the delivery check
  exists to catch).
"""

from __future__ import annotations

import json
import os
import re
from dataclasses import dataclass
from pathlib import Path

#: The native-upload flag of the D10 prototype (protocol section 7 still says
#: ``--attach-file``, which today concatenates text; PROTOCOL-GAPS-2 item 1).
UPLOAD_FLAG = "--upload"
MANIFEST_NAME = "MANIFEST.md"
PROMPT_NAME = "prompt.txt"
BULK_ENV = "SPEC_REVIEW_INPUTS_DIR"
BULK_POINTER = "bulk-root.txt"
ANSWERS_SUBDIR = ("answers", "raw")

_MATRIX_CELL = re.compile(r"^(?P<cluster>[A-Z][A-Z0-9]*)-(?P<fmt>[PFZ])-(?P<svc>CG|GM)-(?P<rep>r[0-9]+)$")
#: Probe and marker cells (protocol 3.3, rule 2): cell id -> (cluster dir, format).
SPECIAL_CELLS = {"PR-M-GM": ("", ""), "PR-Z-CG": ("PR-Z", "Z"), "PR-F13-CG": ("PR-F13", "F")}


class LayoutError(Exception):
    """A path cannot be derived, or a recorded-hash line is malformed."""


# --------------------------------------------------------------------------
# Cell ids
# --------------------------------------------------------------------------
def parse_cell_id(cell: str) -> tuple[str, str]:
    """``(cluster directory, format)`` of a planned cell id.

    ``("", "")`` for the marker test (a typed question, no attachment); the
    probes are ``PR-Z-CG`` (cluster ``PR-Z``) and ``PR-F13-CG`` (``PR-F13``).
    """
    if cell in SPECIAL_CELLS:
        return SPECIAL_CELLS[cell]
    m = _MATRIX_CELL.match(cell)
    if not m:
        raise LayoutError(f"{cell!r} is not a cell id (<cluster>-<P|F|Z>-<CG|GM>-<rN>)")
    return m["cluster"], m["fmt"]


def stem(cell: str, attempt: int) -> str:
    """File stem of an attempt: ``<cell>`` for attempt 1, ``<cell>.a<N>`` after it."""
    if attempt < 1:
        raise LayoutError("attempt numbers start at 1")
    return cell if attempt == 1 else f"{cell}.a{attempt}"


_ANSWER_NAME = re.compile(r"^(?P<cell>.+?)(?:\.a(?P<n>[2-9]|[1-9][0-9]+))?\.md$")


def parse_answer_name(name: str) -> tuple[str, int] | None:
    """``(cell, attempt)`` for an ``answers/raw`` file name that is an answer
    (``<cell>.md`` or ``<cell>.a<N>.md``), else ``None`` (sidecars and strays)."""
    m = _ANSWER_NAME.match(name)
    if not m:
        return None
    try:
        parse_cell_id(m["cell"])
    except LayoutError:
        return None
    return m["cell"], int(m["n"] or 1)


# --------------------------------------------------------------------------
# Recorded hashes (inputs-manifest.md)
# --------------------------------------------------------------------------
def shape_key(cluster: str, rel: str) -> str:
    """Recorded-hash key of a bulk file: ``<cluster>/<rel>``."""
    return f"{cluster}/{rel}"


def prompt_key(cell: str) -> str:
    return f"{cell}/{PROMPT_NAME}"


def hash_line(digest: str, key: str) -> str:
    """One recorded-hash line in ``sha256sum`` form (two spaces)."""
    if not re.fullmatch(r"[0-9a-f]{64}", digest):
        raise LayoutError(f"not a lowercase sha256 hex digest: {digest!r}")
    return f"{digest}  {key}"


_HEX64 = re.compile(r"\b[0-9a-fA-F]{64}\b")
_KEY = re.compile(
    r"(?:^|/)((?:[A-Za-z0-9_-]+/(?:packed\.md|archive\.zip|files/[^/\s]+|MANIFEST\.md))"
    r"|(?:[A-Za-z0-9_-]+/prompt\.txt))$")


def parse_recorded_hashes(text: str) -> dict[str, str]:
    """``key -> sha256`` from the text of ``inputs-manifest.md``.

    A line counts when it holds exactly one 64-hex digest and exactly one token
    that ends in a key (backticks, pipes and ``sha256sum`` spacing are all
    fine, so a markdown table row works too). Two lines giving different
    digests for one key raise ``LayoutError``; any other line is ignored, which
    lets the manifest carry prose and tables beside the recorded hashes.
    """
    out: dict[str, str] = {}
    for line in text.splitlines():
        hexes = _HEX64.findall(line)
        keys = []
        for tok in re.split(r"[\s|`]+", line):
            m = _KEY.search(tok.strip("()[],;"))
            if m:
                keys.append(m.group(1))
        if len(hexes) != 1 or len(keys) != 1:
            continue
        key, digest = keys[0], hexes[0].lower()
        if out.setdefault(key, digest) != digest:
            raise LayoutError(f"inputs-manifest.md gives two different sha256 for {key}")
    return out


# --------------------------------------------------------------------------
# The layout
# --------------------------------------------------------------------------
@dataclass(frozen=True)
class Layout:
    """Every path of the experiment, derived from ``root`` and the bulk directory."""

    root: Path
    bulk: Path

    @classmethod
    def resolve(cls, root: Path, inputs_dir: Path | str | None = None,
                environ: dict | None = None) -> "Layout":
        """Choose the bulk directory (see the module docstring for the order)."""
        root = Path(root)
        env = os.environ if environ is None else environ
        if inputs_dir:
            return cls(root, Path(inputs_dir))
        if env.get(BULK_ENV):
            return cls(root, Path(env[BULK_ENV]))
        pointer = root / "inputs" / BULK_POINTER
        try:
            line = pointer.read_text(encoding="utf-8").strip()
        except FileNotFoundError:
            line = ""
        except OSError as e:
            raise LayoutError(f"cannot read {pointer}: {e.strerror or e}") from e
        return cls(root, Path(line) if line else root / "inputs")

    # -- fixed files ---------------------------------------------------------
    @property
    def approval(self) -> Path:
        return self.root / "SUBMISSIONS-APPROVED"

    @property
    def run_config(self) -> Path:
        return self.root / "run-config.json"

    @property
    def isolation(self) -> Path:
        return self.root / "gemini-isolation.txt"

    @property
    def inputs_manifest(self) -> Path:
        return self.root / "inputs-manifest.md"

    @property
    def log(self) -> Path:
        return self.root / "submission-log.tsv"

    @property
    def answers(self) -> Path:
        return self.root.joinpath(*ANSWERS_SUBDIR)

    @property
    def inputs(self) -> Path:
        return self.root / "inputs"

    @property
    def planted_manifest(self) -> Path:
        """The committable record of the planted RS copy (``planted.py``); the copy
        itself and its key stay out of the repository (protocol 3.4, decision D1)."""
        return self.inputs / "planted-manifest.json"

    @property
    def bulk_pointer(self) -> Path:
        return self.root / "inputs" / BULK_POINTER

    # -- prompts and inputs --------------------------------------------------
    def prompt(self, cell: str) -> Path:
        parse_cell_id(cell)
        return self.inputs / cell / PROMPT_NAME

    def cluster_dir(self, cluster: str) -> Path:
        return self.bulk / cluster

    def packed(self, cluster: str) -> Path:
        return self.cluster_dir(cluster) / "packed.md"

    def archive(self, cluster: str) -> Path:
        return self.cluster_dir(cluster) / "archive.zip"

    def files_dir(self, cluster: str) -> Path:
        return self.cluster_dir(cluster) / "files"

    def manifest_candidates(self, cluster: str) -> tuple[Path, Path]:
        """Where ``MANIFEST.md`` is looked for: the ``files/`` directory (clusters
        with an F shape), then the cluster directory (ladder rungs, gap 16)."""
        return self.files_dir(cluster) / MANIFEST_NAME, self.cluster_dir(cluster) / MANIFEST_NAME

    def manifest(self, cluster: str) -> Path | None:
        return next((p for p in self.manifest_candidates(cluster) if p.is_file()), None)

    def canaries(self, cluster: str) -> Path:
        return self.cluster_dir(cluster) / "canaries.tsv"

    def path_of_key(self, key: str) -> Path:
        """The file a recorded-hash key names (prompts under ``inputs/``, the rest bulk)."""
        if key.endswith("/" + PROMPT_NAME):
            return self.inputs / key
        return self.bulk / key

    def shape_files(self, cell: str) -> list[Path]:
        """The files ``ah ask`` uploads for ``cell``, in upload order (F: sorted
        flat names, ``MANIFEST.md`` last, protocol 7). Raises ``LayoutError`` for
        a shape that is not built; the marker test has none."""
        cluster, fmt = parse_cell_id(cell)
        if not fmt:
            return []
        if fmt == "P":
            files = [self.packed(cluster)]
        elif fmt == "Z":
            files = [self.archive(cluster)]
        else:
            fdir = self.files_dir(cluster)
            if not fdir.is_dir():
                raise LayoutError(f"{fdir} is missing")
            names = sorted(p.name for p in fdir.iterdir()
                           if p.is_file() and not p.name.startswith("."))
            if MANIFEST_NAME in names:
                names.remove(MANIFEST_NAME)
                names.append(MANIFEST_NAME)
            if len(names) < 2 or names[-1] != MANIFEST_NAME:
                raise LayoutError(f"{fdir} needs at least one file and {MANIFEST_NAME}")
            files = [fdir / n for n in names]
        for f in files:
            if not f.is_file():
                raise LayoutError(f"input {f} does not exist")
        return files

    def keys_of(self, cell: str) -> list[str]:
        """Recorded-hash keys of ``shape_files(cell)``."""
        cluster, _ = parse_cell_id(cell)
        return [shape_key(cluster, f.relative_to(self.cluster_dir(cluster)).as_posix())
                for f in self.shape_files(cell)]

    # -- answers -------------------------------------------------------------
    def attempt_paths(self, cell: str, attempt: int) -> dict[str, Path]:
        parse_cell_id(cell)
        base = self.answers / stem(cell, attempt)
        return {"answer": base.with_name(base.name + ".md"),
                "stderr": base.with_name(base.name + ".stderr"),
                "delivery": base.with_name(base.name + ".delivery"),
                "ahlog": base.with_name(base.name + ".ahlog"),
                "meta": base.with_name(base.name + ".meta.json"),
                "check": base.with_name(base.name + ".check.json")}

    def claimed(self) -> set[tuple[str, int]]:
        """``(cell, attempt)`` of every answer file that exists (the attempt was started)."""
        out: set[tuple[str, int]] = set()
        if self.answers.is_dir():
            for f in self.answers.iterdir():
                got = parse_answer_name(f.name) if f.is_file() else None
                if got:
                    out.add(got)
        return out

    def attempts_of(self, cell: str) -> list[int]:
        return sorted(n for c, n in self.claimed() if c == cell)

    def scored(self) -> dict[str, tuple[int, Path]]:
        """``cell -> (attempt, raw answer path)`` of the attempt that is scored:
        the highest-numbered one whose saved check says ``verdict == ok`` and
        ``is_answer``. Cells with no such attempt are absent (not scored)."""
        out: dict[str, tuple[int, Path]] = {}
        for cell, n in sorted(self.claimed()):
            paths = self.attempt_paths(cell, n)
            try:
                chk = json.loads(paths["check"].read_text(encoding="utf-8"))
            except FileNotFoundError:
                continue
            except (OSError, ValueError) as e:
                raise LayoutError(f"cannot read {paths['check']}: {e}") from e
            if chk.get("verdict") == "ok" and chk.get("is_answer") and (
                    cell not in out or n > out[cell][0]):
                out[cell] = (n, paths["answer"])
        return out


def blind_name(cell: str, attempt: int) -> str:
    """The id ``blind.py`` takes for a scored attempt (``RQ-P-CG-r1.a2`` for a retry)."""
    return stem(cell, attempt)
