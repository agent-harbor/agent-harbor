#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# cspell:ignore multirepo runquota BACKOFFICE neighbours sprobs ptext stext
"""Recompute every size figure the experiment protocol quotes (sections 2.1, 2.2, Appendix B).

Why: the ladder's purpose is to measure quality at roughly 50K, 150K and 400K
tokens, and the pilot table of section 2.1 states token and file counts. Those
figures were once computed from a stale master table (v1) and were wrong at
mainline, so they are now generated: this script recomputes each rung and each
pilot from a master table, compares them with the figures the protocol states
(constants below) and, for the v2 table, checks that protocol.md and
scoring-sheet.md really contain those figures. It exits non-zero on any mismatch.

Composition rule (protocol 2.1 and 2.2): the specification files of the
cluster(s), ledger files (third element ``"L"`` of a file entry) excluded (D2),
files de-duplicated across clusters, plus the primer ONCE (de-duplicated by
``(checkout, path)``). Tokens are ``bytes / 4``, the master table's and the
packer's estimator, summed and floor-divided once. The packer's per-heading
overhead is not in these figures: it is measured in R0 on the real pack.

A path that is both primer and spec in a rung is counted once, as primer (the
rule ``gen_bundles.py`` applies). Appendix B's script counts such a path twice;
``compute_rung`` reports the overlap and the Appendix B figure beside it so a
difference is visible instead of forced to match.

Ladder shape (v2): every rung is one repository, and every cluster a rung adds
must be a neighbour from the seams list: named as a seam by a cluster already in
the rung, or naming one (``seam_problem``). The anchor may be a cluster added
earlier in the same step (a second hop); the printed note says which.

Pilot figures also cover the Gemini ten-file cap (``F`` and ``Z`` carry spec
files, primer files and MANIFEST.md) and the flat-name rule of section 2.1
(path with ``/`` replaced by ``__``, prefixed with the checkout only in a
multi-checkout cluster; duplicate names such as several README.md files must
come out distinct).

    python3 -I ladder_check.py [--table master-table-v2.json] [--protocol protocol.md]

The table's schema string selects the figures: ``spec-review-master-table/2``
the v2 set (stated in protocol.md and scoring-sheet.md), anything else the v1
set (kept so the superseded v1 figures stay reproducible and testable).
"""

from __future__ import annotations

import argparse
import dataclasses
import json
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
DATA = HERE.parent
TABLE_V1 = DATA / "master-table.json"
TABLE_V2 = DATA / "master-table-v2.json"
TABLE = TABLE_V1  # historical name: the v1 table, used by the v1 tests
DEFAULT_TABLE = TABLE_V2
PROTOCOL = DATA / "experiment" / "protocol.md"
SCORING_SHEET = DATA / "experiment" / "scoring-sheet.md"

GEMINI_FILE_CAP = 10  # service-limits.md 2.3, vendor, claimed-not-confirmed
SIZE_RULE = (30_000, 150_000)  # the table's size_rule, in review tokens

# v1 (superseded) clusters
RS = "rb-store-and-local-caching"
BUILD = "rb-build-engine-and-incremental-invalidation"

# v2 clusters
LD_TESTS = "rb-test-and-benchmark-designs"
LD_HCR = "rb-hcr-and-codetracer-integration"
LD_EDGES = "rb-test-edges-daemons-and-resources"
RUNQUOTA = "runquota-observation-store"
BACKOFFICE = "bod-partner-finance"


@dataclasses.dataclass(frozen=True)
class RungSpec:
    name: str
    target_tokens: int  # protocol 2.2 "Targets"
    clusters: tuple[str, ...]
    stated_tokens: int  # protocol 2.2 table
    stated_spec_files: int
    stated_primer_files: int
    tolerance: float | None  # fraction around target; None where none is stated
    check_seams: bool = False  # v2: every added cluster must be a seam neighbour


RUNGS_V1 = (
    RungSpec("RS", 63_000, (RS,), 62_808, 7, 5, None),
    RungSpec("LD2", 150_000, (RS, BUILD), 141_667, 18, 5, 0.15),
    RungSpec("LD3", 400_000,
             (RS, BUILD, "rb-locking-and-lock-files", "rb-workspace-and-multirepo",
              "rb-cli-surface"), 398_288, 99, 5, 0.15),
)
RUNGS = RUNGS_V1  # historical name

# The ladder the protocol runs: the pilot RS is the base rung (its planted copy and
# its P cells are the rung), so the base cannot be about 50K: the smallest pilot that
# meets the size rule is 44K review tokens and every pilot carries a 24K primer.
# Targets are therefore 2x and about 4x the base (sizes-v2.md, "The ladder").
RUNGS_V2 = (
    RungSpec("RS", 120_000, (LD_EDGES,), 120_321, 9, 5, None, True),
    RungSpec("LD2", 240_000, (LD_EDGES, LD_HCR), 239_062, 24, 5, 0.15, True),
    RungSpec("LD3", 450_000, (LD_EDGES, LD_HCR, BUILD), 454_432, 35, 5, 0.15, True),
)

# The literal 50K / 150K / 400K ladder the manager asked for (one repository, ledgers
# excluded, primer once, each rung the previous plus seam neighbours). It cannot be
# nested on a pilot, so it needs its own base-rung cells and a second planted copy;
# that is a protocol change for the operator to approve, kept here so its figures are
# reproducible: ``--ladder literal``.
RUNGS_V2_LITERAL = (
    RungSpec("LD1", 50_000, (LD_TESTS,), 49_306, 16, 5, 0.15, True),
    RungSpec("LD2", 150_000, (LD_TESTS, LD_HCR), 168_046, 31, 5, 0.15, True),
    # +19.9 percent: the only seam chain in reprobuild-specs that reaches the 400K region.
    RungSpec("LD3", 400_000, (LD_TESTS, LD_HCR, LD_EDGES, BUILD), 479_738, 51, 5, 0.20, True),
)


@dataclasses.dataclass(frozen=True)
class PilotSpec:
    code: str
    cluster: str
    stated_review_tokens: int  # spec files only, ledgers excluded (the table's est_review_tokens)
    stated_input_tokens: int  # spec + primer once: what a P cell holds before packer overhead
    stated_spec_files: int
    stated_primer_files: int
    stated_ledger_files: int
    stated_ledger_tokens: int
    stated_f_files: int  # spec + primer + MANIFEST.md
    stated_readme_names: int | None = None  # README.md names that flat naming must keep distinct


PILOTS_V1 = (
    PilotSpec("RQ", "runquota-observation-store", 31_335, 49_836, 6, 2, 0, 0, 9, 4),
    PilotSpec("RS", RS, 42_553, 62_808, 7, 5, 4, 23_947, 13),
)
PILOTS_V2 = (
    PilotSpec("RQ", RUNQUOTA, 44_519, 91_777, 6, 2, 0, 0, 9, 4),
    PilotSpec("RS", LD_EDGES, 96_321, 120_321, 9, 5, 8, 184_993, 15),
    PilotSpec("BP", BACKOFFICE, 140_166, 140_166, 9, 0, 0, 0, 10),
)


class LadderError(Exception):
    """The table does not contain what a rung or pilot needs."""


def _is_ledger(entry: list) -> bool:
    return "L" in (entry[2] if len(entry) > 2 else "")


def _cluster(table: dict, name: str, what: str) -> dict:
    for c in table["clusters"]:
        if c["name"] == name:
            return c
    raise LadderError(f"cluster {name!r} ({what}) is not in the table")


@dataclasses.dataclass
class RungResult:
    spec: RungSpec
    spec_files: int
    primer_files: int
    tokens: int
    appendix_b_tokens: int  # the protocol's own script, for comparison
    overlap: list[tuple[str, str]]  # paths that are both spec and primer
    repos: list[str]
    seam_notes: list[str] = dataclasses.field(default_factory=list)
    seam_problems: list[str] = dataclasses.field(default_factory=list)

    @property
    def paths(self) -> int:
        return self.spec_files + self.primer_files

    @property
    def ratio(self) -> float:
        return self.tokens / self.spec.target_tokens

    def problems(self) -> list[str]:
        s, out = self.spec, []
        if self.tokens != s.stated_tokens:
            out.append(f"{s.name}: computed {self.tokens:,} tokens, protocol states {s.stated_tokens:,}")
        if (self.spec_files, self.primer_files) != (s.stated_spec_files, s.stated_primer_files):
            out.append(f"{s.name}: computed {self.spec_files} spec + {self.primer_files} primer files, "
                       f"protocol states {s.stated_spec_files} + {s.stated_primer_files}")
        if s.tolerance is not None:
            lo, hi = s.target_tokens * (1 - s.tolerance), s.target_tokens * (1 + s.tolerance)
            if not lo <= self.tokens <= hi:
                out.append(f"{s.name}: {self.tokens:,} tokens is outside {lo:,.0f} to {hi:,.0f}")
        if len(self.repos) != 1:
            out.append(f"{s.name}: spans {len(self.repos)} repositories, the ladder keeps one")
        out += [f"{s.name}: {p}" for p in self.seam_problems]
        if self.appendix_b_tokens != self.tokens:
            out.append(f"{s.name}: Appendix B's script gives {self.appendix_b_tokens:,} "
                       f"(counts {len(self.overlap)} spec-and-primer path(s) twice)")
        return out


def seam_problem(table: dict, spec: RungSpec) -> tuple[list[str], list[str]]:
    """(notes, problems): is every added cluster a seam neighbour of the rung so far?

    The first cluster is the base. Each later cluster must be named as a seam by
    an earlier cluster of the rung, or name an earlier one as its seam.
    """
    notes, problems = [], []
    for i, name in enumerate(spec.clusters[1:], start=1):
        seams = set(_cluster(table, name, f"rung {spec.name}").get("seams", []))
        anchors = []
        for earlier in spec.clusters[:i]:
            e_seams = set(_cluster(table, earlier, f"rung {spec.name}").get("seams", []))
            if earlier in seams or name in e_seams:
                anchors.append(earlier)
        if anchors:
            notes.append(f"{name}: seam of {', '.join(anchors)}")
        else:
            problems.append(f"{name} is not a seam neighbour of {', '.join(spec.clusters[:i])}")
    return notes, problems


def compute_rung(table: dict, spec: RungSpec) -> RungResult:
    """One rung from the master table (see the module docstring for the rule)."""
    body: dict[tuple[str, str], int] = {}
    primer: dict[tuple[str, str], int] = {}
    for name in spec.clusters:
        cl = _cluster(table, name, f"rung {spec.name}")
        for co, entries in cl.get("files", {}).items():
            for e in entries:
                if not _is_ledger(e):
                    body[(co, e[0])] = e[1]
        for co, entries in cl.get("primer", {}).items():
            for e in entries:
                primer[(co, e[0])] = e[1]
    overlap = sorted(set(body) & set(primer))
    deduped = {k: v for k, v in body.items() if k not in primer}
    tokens = (sum(deduped.values()) + sum(primer.values())) // 4
    appendix_b = (sum(body.values()) + sum(primer.values())) // 4
    notes, sprobs = seam_problem(table, spec) if spec.check_seams else ([], [])
    return RungResult(spec, len(deduped), len(primer), tokens, appendix_b, overlap,
                      sorted({co for co, _ in deduped}), notes, sprobs)


def profile(table: dict) -> tuple[tuple[RungSpec, ...], tuple[PilotSpec, ...], bool]:
    """(rungs, pilots, is_v2) for the table's schema string."""
    if str(table.get("schema", "")).endswith("/2"):
        return RUNGS_V2, PILOTS_V2, True
    return RUNGS_V1, PILOTS_V1, False


def compute_all(table: dict, rungs: tuple[RungSpec, ...] | None = None) -> list[RungResult]:
    return [compute_rung(table, r) for r in (rungs if rungs is not None else profile(table)[0])]


def format_line(r: RungResult) -> str:
    """The line Appendix B prints (so the output can be diffed against section 2.2)."""
    return (f"{r.spec.name}: {r.spec_files} spec files + {r.primer_files} primer = {r.paths} paths, "
            f"{r.tokens} tokens, {r.ratio:.2f} of target, repos {r.repos}")


def flat_names(spec_and_primer: list[tuple[str, str]]) -> list[str]:
    """Flat file names of F and Z (protocol 2.1): ``/`` becomes ``__``; the checkout's
    last component is prefixed only when the cluster spans several checkouts."""
    multi = len({co for co, _ in spec_and_primer}) > 1
    out = []
    for co, path in spec_and_primer:
        name = path.replace("/", "__")
        out.append(f"{co.rstrip('/').rsplit('/', 1)[-1]}__{name}" if multi else name)
    return out


@dataclasses.dataclass
class PilotResult:
    spec: PilotSpec
    review_tokens: int
    input_tokens: int
    spec_files: int
    primer_files: int
    ledger_files: int
    ledger_tokens: int
    f_files: int
    readme_names: int
    duplicate_flat_names: list[str]
    in_size_rule: bool
    attention: list[str]

    @property
    def cap(self) -> str:
        if self.f_files > GEMINI_FILE_CAP:
            return f"over: {self.f_files} > {GEMINI_FILE_CAP}"
        return "at the cap" if self.f_files == GEMINI_FILE_CAP else "under"

    def problems(self) -> list[str]:
        s, out = self.spec, []
        pairs = (("review tokens", self.review_tokens, s.stated_review_tokens),
                 ("input tokens", self.input_tokens, s.stated_input_tokens),
                 ("spec files", self.spec_files, s.stated_spec_files),
                 ("primer files", self.primer_files, s.stated_primer_files),
                 ("ledger files", self.ledger_files, s.stated_ledger_files),
                 ("ledger tokens", self.ledger_tokens, s.stated_ledger_tokens),
                 ("files in F and Z", self.f_files, s.stated_f_files))
        for what, got, want in pairs:
            if got != want:
                out.append(f"{s.code}: computed {got:,} {what}, protocol states {want:,}")
        if s.stated_readme_names is not None and self.readme_names != s.stated_readme_names:
            out.append(f"{s.code}: computed {self.readme_names} README.md files, protocol states "
                       f"{s.stated_readme_names}")
        if self.duplicate_flat_names:
            out.append(f"{s.code}: flat names collide: {', '.join(self.duplicate_flat_names)}")
        if not self.in_size_rule:
            out.append(f"{s.code}: {self.review_tokens:,} review tokens is outside the size rule "
                       f"{SIZE_RULE[0]:,} to {SIZE_RULE[1]:,}")
        out += [f"{s.code}: {a}" for a in self.attention]
        return out


def compute_pilot(table: dict, spec: PilotSpec, check_attention: bool = True) -> PilotResult:
    cl = _cluster(table, spec.cluster, f"pilot {spec.code}")
    body: list[tuple[str, str, int]] = []
    ledgers: list[int] = []
    primer: dict[tuple[str, str], int] = {}
    for co, entries in cl.get("files", {}).items():
        for e in entries:
            if _is_ledger(e):
                ledgers.append(e[1])
            else:
                body.append((co, e[0], e[1]))
    for co, entries in cl.get("primer", {}).items():
        for e in entries:
            primer[(co, e[0])] = e[1]
    spec_only = [(co, p, b) for co, p, b in body if (co, p) not in primer]
    all_paths = [(co, p) for co, p, _ in spec_only] + list(primer)
    names = flat_names(all_paths)
    dupes = sorted({n for n in names if names.count(n) > 1})
    review = sum(b for _, _, b in spec_only) // 4
    attention = []
    if check_attention:
        if cl.get("needs_attention"):
            attention.append("needs_attention is set in the table")
        if not cl.get("resolved_at"):
            attention.append("not resolved at a mainline ref")
        if cl.get("tier") not in ("A", "B") or cl.get("status") == "skip":
            attention.append(f"tier {cl.get('tier')} status {cl.get('status')} is not reviewable")
    return PilotResult(
        spec, review, (sum(b for _, _, b in spec_only) + sum(primer.values())) // 4,
        len(spec_only), len(primer), len(ledgers), sum(ledgers) // 4, len(all_paths) + 1,
        sum(1 for _, p in all_paths if p.rsplit("/", 1)[-1] == "README.md"), dupes,
        SIZE_RULE[0] <= review <= SIZE_RULE[1], attention)


def format_pilot(r: PilotResult) -> str:
    return (f"{r.spec.code} {r.spec.cluster}: {r.spec_files} spec + {r.primer_files} primer, "
            f"{r.ledger_files} ledgers left out ({r.ledger_tokens:,} tokens), "
            f"review {r.review_tokens:,}, input {r.input_tokens:,}, "
            f"F/Z files with MANIFEST {r.f_files} ({r.cap}), README.md {r.readme_names}")


def text_problems(protocol: Path, sheet: Path, rungs, pilots) -> list[str]:
    """Every stated figure must appear in protocol.md and the ladder ones also in the sheet."""
    try:
        ptext = protocol.read_text(encoding="utf-8")
        stext = sheet.read_text(encoding="utf-8")
    except OSError as e:
        return [f"cannot read the text to check: {e}"]
    out = []
    for fig in sorted({f"{r.stated_tokens:,}" for r in rungs} | {f"{p.stated_input_tokens:,}" for p in pilots}):
        if fig not in ptext:
            out.append(f"{protocol.name} does not contain the figure {fig}")
    for fig in sorted({f"{r.stated_tokens:,}" for r in rungs}):
        if fig not in stext:
            out.append(f"{sheet.name} does not contain the figure {fig}")
    for pilot in pilots:
        if pilot.cluster not in ptext:
            out.append(f"{protocol.name} does not name the pilot {pilot.cluster}")
    for pilot in pilots:
        if pilot.code == "RS" and pilot.cluster not in stext:
            out.append(f"{sheet.name} does not name the pilot {pilot.cluster}")
    return out


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("table_pos", nargs="?", type=Path, metavar="table",
                    help="same as --table (kept for the old command line)")
    ap.add_argument("--table", type=Path, default=None, help=f"master table (default {DEFAULT_TABLE.name})")
    ap.add_argument("--protocol", type=Path, default=PROTOCOL)
    ap.add_argument("--sheet", type=Path, default=SCORING_SHEET)
    ap.add_argument("--ladder", choices=("protocol", "literal"), default="protocol",
                    help="'literal' checks the 50K/150K/400K alternative of sizes-v2.md (no text check)")
    ap.add_argument("--no-text", action="store_true",
                    help="do not check that protocol.md and scoring-sheet.md contain the figures")
    args = ap.parse_args(argv)
    path = args.table or args.table_pos or DEFAULT_TABLE
    try:
        table = json.loads(path.read_text(encoding="utf-8"))
        rungs, pilots, is_v2 = profile(table)
        if args.ladder == "literal":
            if not is_v2:
                raise LadderError("--ladder literal needs the v2 table")
            rungs, args.no_text = RUNGS_V2_LITERAL, True
        results = compute_all(table, rungs)
        pilot_results = [compute_pilot(table, p, check_attention=is_v2) for p in pilots]
    except (OSError, ValueError, KeyError, LadderError) as e:
        print(f"error: {e}", file=sys.stderr)
        return 2
    problems: list[str] = []
    for p in pilot_results:
        print(format_pilot(p))
        problems += p.problems()
    for r in results:
        print(format_line(r))
        for n in r.seam_notes:
            print(f"    {n}")
        problems += r.problems()
    if is_v2 and not args.no_text:
        problems += text_problems(args.protocol, args.sheet, rungs, pilots)
    for p in problems:
        print(f"MISMATCH {p}")
    print("MISMATCH" if problems else "figures ok: pilots and ladder match the protocol's figures")
    return 1 if problems else 0


if __name__ == "__main__":
    sys.exit(main())
