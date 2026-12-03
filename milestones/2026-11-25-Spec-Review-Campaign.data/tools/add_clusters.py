#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Add hand-defined clusters to an existing round (its table, names, prompts and bundles).

``add_clusters.py --root R --template CLUSTER --prompts-from DIR --spec specs.json`` where ``specs.json`` is a
list of ``{name, persona, neighbours, paths}``. Each new cluster copies the structural fields of the template
cluster (repository mirror, wave, refs), lists the given paths (sizes are measured when the bundle is packed),
is pinned at the current tip of the mirror branch, and gets the prompts of ``--prompts-from`` with the persona and
neighbour line replaced. Names go to the front of ``names.txt`` and, sorting first, run first. The bundles are
packed by ``gen_bundles.py``, not here. Library use: ``build_cluster``, ``adapt_prompt``.
"""
from __future__ import annotations

import argparse
import copy
import json
import re
import subprocess
from pathlib import Path


def build_cluster(template: dict, spec: dict, tip: tuple[str, str]) -> dict:
    c = copy.deepcopy(template)
    mirror = next(iter(c["files"]))
    c["name"], c["persona"] = spec["name"], spec["persona"]
    c["rationale"] = spec["persona"] + ": " + ", ".join(Path(p).name for p in spec["paths"])
    c["files"] = {mirror: [[p, 0] for p in spec["paths"]]}
    c["seams"], c["primer"], c["flags"] = [], {}, []
    for r in c.get("resolved_at") or []:
        r["commit"], r["date"] = tip
    return c


def adapt_prompt(text: str, persona: str, neighbours: list[str]) -> str:
    text = re.sub(r"(Review as this kind of expert: ).*?\.\n", lambda m: m.group(1) + persona + ".\n", text, count=1)
    return re.sub(r"(by name only[^:]*: ).*?\.\n", lambda m: m.group(1) + ", ".join(neighbours) + ".\n", text, count=1,
                  flags=re.S)


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--root", type=Path, required=True)
    ap.add_argument("--template", required=True)
    ap.add_argument("--prompts-from", type=Path, required=True)
    ap.add_argument("--spec", type=Path, required=True)
    a = ap.parse_args(argv)
    table = json.loads((a.root / "table.json").read_text(encoding="utf-8"))
    template = next(c for c in table["clusters"] if c["name"] == a.template)
    mirror = next(iter(template["files"]))
    out = subprocess.run(["git", "-C", mirror, "log", "-1", "--format=%H%n%cI", template["resolved_at"][0]["ref"]],
                         check=True, capture_output=True, text=True).stdout.split("\n")
    specs = json.loads(a.spec.read_text(encoding="utf-8"))
    have = {c["name"] for c in table["clusters"]}
    names = [s["name"] for s in specs]
    for s in specs:
        if s["name"] in have:
            continue
        table["clusters"].append(build_cluster(template, s, (out[0], out[1])))
        d = a.root / "prompts" / s["name"]
        d.mkdir(parents=True, exist_ok=True)
        for f in a.prompts_from.glob("*.txt"):
            (d / f.name).write_text(adapt_prompt(f.read_text(encoding="utf-8"), s["persona"], s["neighbours"]),
                                    encoding="utf-8")
    (a.root / "table.json").write_text(json.dumps(table, indent=1) + "\n", encoding="utf-8")
    old = (a.root / "names.txt").read_text().split()
    (a.root / "names.txt").write_text("\n".join(names + [n for n in old if n not in names]) + "\n", encoding="utf-8")
    print(" ".join(names))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
