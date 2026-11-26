#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# cspell:ignore multirepo
"""Recompute the size-ladder rungs of protocol section 2.2 (Appendix B).

Why: the ladder's whole purpose is to measure quality at roughly 63K, 150K and
400K tokens, so the token totals printed in the protocol and the scoring sheet
(RS 62,808, LD2 141,667, LD3 398,288) must be reproducible from
``master-table.json`` rather than trusted. This script recomputes each rung
from the table and exits non-zero when a rung differs from the stated figure,
when the path counts differ, or when a rung falls outside its tolerance band.

Composition rule (protocol 2.1 and 2.2): the specification files of the rung's
clusters, ledger files (third element ``"L"`` of a file entry) excluded (D2),
files de-duplicated across clusters, plus the primer ONCE (de-duplicated by
``(checkout, path)``). Tokens are ``bytes / 4``, the master table's and the
packer's estimator, summed over the rung and floor-divided once.

A path that is both primer and spec in a rung is counted once, as primer (the
rule ``gen_bundles.py`` applies). Appendix B's script counts such a path twice;
``compute_rung`` reports the overlap and the Appendix B figure beside it so a
difference is visible instead of forced to match.

    python3 -I ladder_check.py [master-table.json]
"""

from __future__ import annotations

import argparse
import dataclasses
import json
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
TABLE = HERE.parent / "master-table.json"

RS = "rb-store-and-local-caching"
BUILD = "rb-build-engine-and-incremental-invalidation"


@dataclasses.dataclass(frozen=True)
class RungSpec:
    name: str
    target_tokens: int  # protocol 2.2 "Targets"
    clusters: tuple[str, ...]
    stated_tokens: int  # protocol 2.2 table
    stated_spec_files: int
    stated_primer_files: int
    tolerance: float | None  # fraction around target; None where none is stated


RUNGS = (
    RungSpec("RS", 63_000, (RS,), 62_808, 7, 5, None),
    RungSpec("LD2", 150_000, (RS, BUILD), 141_667, 18, 5, 0.15),
    RungSpec("LD3", 400_000,
             (RS, BUILD, "rb-locking-and-lock-files", "rb-workspace-and-multirepo",
              "rb-cli-surface"), 398_288, 99, 5, 0.15),
)


class LadderError(Exception):
    """The table does not contain what a rung needs."""


@dataclasses.dataclass
class RungResult:
    spec: RungSpec
    spec_files: int
    primer_files: int
    tokens: int
    appendix_b_tokens: int  # the protocol's own script, for comparison
    overlap: list[tuple[str, str]]  # paths that are both spec and primer
    repos: list[str]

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
        if self.appendix_b_tokens != self.tokens:
            out.append(f"{s.name}: Appendix B's script gives {self.appendix_b_tokens:,} "
                       f"(counts {len(self.overlap)} spec-and-primer path(s) twice)")
        return out


def compute_rung(table: dict, spec: RungSpec) -> RungResult:
    """One rung from the master table (see the module docstring for the rule)."""
    by_name = {c["name"]: c for c in table["clusters"]}
    body: dict[tuple[str, str], int] = {}
    primer: dict[tuple[str, str], int] = {}
    for name in spec.clusters:
        if name not in by_name:
            raise LadderError(f"cluster {name!r} (rung {spec.name}) is not in the table")
        cl = by_name[name]
        for co, entries in cl.get("files", {}).items():
            for e in entries:
                if "L" not in (e[2] if len(e) > 2 else ""):
                    body[(co, e[0])] = e[1]
        for co, entries in cl.get("primer", {}).items():
            for e in entries:
                primer[(co, e[0])] = e[1]
    overlap = sorted(set(body) & set(primer))
    deduped = {k: v for k, v in body.items() if k not in primer}
    tokens = (sum(deduped.values()) + sum(primer.values())) // 4
    appendix_b = (sum(body.values()) + sum(primer.values())) // 4
    return RungResult(spec, len(deduped), len(primer), tokens, appendix_b, overlap,
                      sorted({co for co, _ in deduped}))


def compute_all(table: dict, rungs: tuple[RungSpec, ...] = RUNGS) -> list[RungResult]:
    return [compute_rung(table, r) for r in rungs]


def format_line(r: RungResult) -> str:
    """The line Appendix B prints (so the output can be diffed against section 2.2)."""
    return (f"{r.spec.name}: {r.spec_files} spec files + {r.primer_files} primer = {r.paths} paths, "
            f"{r.tokens} tokens, {r.ratio:.2f} of target, repos {r.repos}")


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("table", nargs="?", type=Path, default=TABLE)
    args = ap.parse_args(argv)
    try:
        table = json.loads(args.table.read_text(encoding="utf-8"))
        results = compute_all(table)
    except (OSError, ValueError, KeyError, LadderError) as e:
        print(f"error: {e}", file=sys.stderr)
        return 2
    problems: list[str] = []
    for r in results:
        print(format_line(r))
        problems += r.problems()
    for p in problems:
        print(f"MISMATCH {p}")
    print("MISMATCH" if problems else "ladder ok: all rungs match the protocol's figures")
    return 1 if problems else 0


if __name__ == "__main__":
    sys.exit(main())
