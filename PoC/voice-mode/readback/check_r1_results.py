#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Check a VUC-R1 read-back latency export (r1_bench.py export): the
verification vuc_r1_readback_latency.

    python3 check_r1_results.py results/<date>-m1-mini-r1-latency.json

Exit 0: the export is valid and the pre-registered threshold holds on the
primary end rule (PASS). Exit 2: valid, and it does not (FAIL). Exit 1:
invalid (one FAIL line per problem).

It checks that:
- the schema is r1_bench's and the host mode m1-mini;
- the pre-registration the export carries is r1_prereg.json as committed
  in the pre-registration commit the export names (git show), and that
  file's threshold is the approved one (THRESHOLD below);
- the corpus is VUC-T1's committed manifest: its sha256 is the one the
  export recorded and the one the pre-registration names, and the same file
  is in the pre-registration commit;
- every run's recorded hashes of the pipeline files equal those files in
  the pre-registration commit, so the measured code is the registered code,
  or in a deviation commit the export declares (meta.deviation_commits),
  which may differ from the pre-registration commit in r1_bench.py alone
  (the harness: 2026-11-26's gpu2-lock gate), never in the pipeline's other
  files or the pre-registration;
- each run's validity reasons recompute, and each rule has at least the
  registered number of counted runs, each covering the 120 utterances once;
- for every counted record, T4 on the stored transcript, compose and both
  renders reproduce the stored corrected text, corrections, understood
  action, destination, CLI and page hashes and spoken text;
- every rule's summary (each stage, each total, per context, the
  diagnostics), the verdicts, the overall verdict and the load summary
  equal a recomputation from the stored timestamps;
- the load guard's rule version the export names (meta.guard_rule; none:
  the original "since-first-check") is the one every run's guard checks
  were made under, with that version's limits;
- the markdown beside the JSON states the verdict and carries
  guard.EVERYDAY_LABEL.

Standard library only.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import subprocess
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))

import r1_bench as bench  # noqa: E402
import r1_readback as R  # noqa: E402

guard = bench.guard
PREREG_REPO_PATH = "PoC/voice-mode/readback/r1_prereg.json"
BENCH_REPO_PATH = "PoC/voice-mode/readback/r1_bench.py"
INVALID, PASS, FAIL = 1, 0, 2
# The approved threshold (2026-11-25, Zahary Karadjov), written here as well
# so that a pre-registration edited to loosen it fails.
THRESHOLD = {"shown_p50_s": 1.5, "shown_p90_s": 2.5, "first_audio_p50_s": 2.5, "first_audio_p90_s": 4.0}


def _norm(v):
    return json.loads(json.dumps(v, default=str))


def committed(commit: str, path: str, repo: Path) -> bytes | None:
    """The file at `path` in `commit` (None: not found)."""
    try:
        r = subprocess.run(["git", "-C", str(repo), "show", f"{commit}:{path}"], capture_output=True, timeout=30)
    except (OSError, subprocess.TimeoutExpired):
        return None
    return r.stdout if r.returncode == 0 else None


def check_prereg(ex: dict, repo: Path) -> list[str]:
    out = []
    commit = (ex.get("meta") or {}).get("prereg_commit")
    if not commit:
        return ["the export names no pre-registration commit"]
    raw = committed(commit, PREREG_REPO_PATH, repo)
    if raw is None:
        return [f"{PREREG_REPO_PATH} is not in commit {commit}"]
    reg = json.loads(raw)
    if _norm(ex.get("prereg")) != reg:
        out.append("the export's pre-registration differs from the committed r1_prereg.json")
    if reg != bench.PREREG:
        out.append("r1_prereg.json in the tree differs from the committed one")
    th = reg.get("threshold") or {}
    for k, v in THRESHOLD.items():
        if th.get(k) != v:
            out.append(f"threshold {k} is {th.get(k)}, approved {v}")
    man = ex.get("manifest") or {}
    want = reg["corpus"]["manifest_sha256"]
    if man.get("sha256") != want:
        out.append(f"the export's manifest sha256 {man.get('sha256')} is not the registered {want}")
    raw_m = committed(commit, reg["corpus"]["manifest"], repo)
    if raw_m is None or hashlib.sha256(raw_m).hexdigest() != want:
        out.append("the corpus manifest in the pre-registration commit is not the registered one")
    local = repo / reg["corpus"]["manifest"]
    if not local.exists() or hashlib.sha256(local.read_bytes()).hexdigest() != want:
        out.append("the corpus manifest in the tree is not the registered one")
    if man.get("count") != reg["corpus"]["count"]:
        out.append(f"corpus count {man.get('count')}, registered {reg['corpus']['count']}")
    names = list(reg["pipeline"]["files"]) + [PREREG_REPO_PATH]

    def hashes(c: str) -> dict:
        return {f: (hashlib.sha256(b).hexdigest() if (b := committed(c, f, repo)) is not None else None)
                for f in names}

    want_h = hashes(commit)
    for f, h in want_h.items():
        if h is None:
            out.append(f"{f} is not in commit {commit}")
    # Declared deviations: later commits that changed only the bench harness
    # (r1_bench.py), never the pre-registration or the pipeline's other files.
    allowed = [want_h]
    for dev in (ex.get("meta") or {}).get("deviation_commits") or []:
        h = hashes(dev)
        changed = sorted(f for f in names if h[f] != want_h[f])
        if any(f != BENCH_REPO_PATH for f in changed) or None in h.values():
            out.append(f"deviation commit {dev} changes {', '.join(changed) or 'nothing'}, not only {BENCH_REPO_PATH}")
            continue
        allowed.append(h)
    for run in ex.get("runs") or []:
        got = run.get("file_sha256") or {}
        if not any(all(got.get(f) == a[f] for f in names) for a in allowed):
            bad = sorted(f for f in names if got.get(f) != want_h[f])
            out.append(f"{run.get('name')}: measured with {', '.join(bad)} other than in {commit} or a declared "
                       "deviation commit")
    return out


def check_guard_rule(ex: dict) -> list[str]:
    """The load guard's rule version the export names is the one every run's checks were made under."""
    es = bench.es
    meta = ex.get("meta") or {}
    rule = meta.get("guard_rule", es.ORIGINAL_GUARD_RULE)
    if rule not in es.GUARD_RULES:
        return [f"unknown guard rule {rule!r}"]
    out = []
    if meta.get("guard_limits") != es.GUARD_RULES[rule]:
        out.append(f"guard limits {meta.get('guard_limits')} are not rule {rule}'s")
    for run in ex.get("runs") or []:
        used = {c.get("guard_rule", es.ORIGINAL_GUARD_RULE) for c in run.get("guard_checks") or []}
        if used - {rule}:
            out.append(f"{run.get('name')}: guard checks under {sorted(used)}, the export names {rule}")
    return out


def check_records(ex: dict, manifest: dict) -> list[str]:
    """Re-run correction, composition and the renders on every counted record's stored transcript."""
    out = []
    groups = bench.groups_by_key(manifest)
    correctors = {k: R.corrector(g["material"]) for k, g in groups.items()}
    template = R.PAGE_TEMPLATE.read_text()
    for run in ex.get("runs") or []:
        if run.get("reasons"):
            continue
        for rec in run["records"]:
            for i, p in enumerate(rec.get("pipelines") or []):
                if p.get("transcript") is None:
                    continue
                key = (rec["context"], rec["group"])
                res = correctors[key].correct(p["transcript"])
                rb = R.compose(rec["id"], rec["context"], groups[key]["name"], res)
                cli, page = R.render_cli(rb), R.render_page(rb, template)
                want = {"corrected": rb.corrected, "corrections": [c.as_dict() for c in res.corrections],
                        "understood": rb.understood, "destination": rb.destination,
                        "cli_sha256": hashlib.sha256(cli.encode()).hexdigest(),
                        "page_sha256": hashlib.sha256(page.encode()).hexdigest(), "spoken": R.spoken_text(rb)}
                bad = [k for k, v in want.items() if _norm(p.get(k)) != _norm(v)]
                if bad:
                    out.append(f"{run['name']} {rec['id']} pipeline {i}: {', '.join(bad)} do not recompute")
    return out


def check(path: Path, repo: Path | None = None) -> tuple[int, list[str], dict]:
    repo = repo or bench.REPO
    ex = json.loads(Path(path).read_text())
    problems = []
    if ex.get("schema") != bench.SCHEMA:
        problems.append(f"schema {ex.get('schema')!r}, expected {bench.SCHEMA!r}")
    if ex.get("host_mode") != "m1-mini":
        problems.append(f"host mode {ex.get('host_mode')!r}, expected m1-mini")
    if ex.get("primary") != bench.PRIMARY:
        problems.append(f"primary rule {ex.get('primary')!r}, registered {bench.PRIMARY!r}")
    problems += check_prereg(ex, repo)
    problems += check_guard_rule(ex)
    manifest = bench.load_manifest(repo / bench.PREREG["corpus"]["manifest"])
    for run in ex.get("runs") or []:
        stripped = {k: v for k, v in run.items() if k != "reasons"}
        if run.get("reasons") != bench.run_validity(stripped, manifest):
            problems.append(f"{run.get('name')}: validity reasons do not recompute")
    t1_records = None
    t1_path = (ex.get("meta") or {}).get("t1_export")
    if t1_path:
        t1_records = json.loads((repo / t1_path).read_text())["records"]
    runs = [{k: v for k, v in r.items() if k != "reasons"} for r in ex.get("runs") or []]
    re_ex = bench.build_export(runs, manifest, (ex.get("manifest") or {}).get("sha256"), ex.get("meta") or {},
                               t1_records)
    for k in ("rules", "verdict", "load"):
        if _norm(ex.get(k)) != _norm(re_ex[k]):
            problems.append(f"{k} does not recompute from the stored runs")
    for rule, s in re_ex["rules"].items():
        if not s["enough_runs"]:
            problems.append(f"rule {rule}: {s['runs']} counted runs, registered at least {bench.MIN_RUNS}")
    problems += check_records(ex, manifest)
    md = Path(str(path)[: -len(".json")] + ".md") if str(path).endswith(".json") else None
    if md is None or not md.exists():
        problems.append("no markdown beside the export")
    else:
        text = md.read_text()
        if f"**{ex.get('verdict')}**" not in text:
            problems.append("the markdown does not state the verdict")
        if guard.EVERYDAY_LABEL not in text:
            problems.append("the markdown lacks the everyday-use label")
    if problems:
        return INVALID, problems, re_ex
    return (PASS if re_ex["verdict"] == "PASS" else FAIL), [], re_ex


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("export", type=Path)
    ap.add_argument("--repo", type=Path, default=None, help="the git checkout holding the pre-registration commit")
    args = ap.parse_args(argv)
    code, problems, ex = check(args.export, args.repo)
    for p in problems:
        print(f"FAIL: {p}")
    if code == INVALID:
        return code
    prim = ex["rules"][ex["primary"]]
    print(f"{ex['verdict']}: shown p50 {prim['shown']['median']} p90 {prim['shown']['p90']}, first audio p50 "
          f"{prim['first_audio']['median']} p90 {prim['first_audio']['p90']} ({prim['records']} records, "
          f"rule {ex['primary']})")
    return code


if __name__ == "__main__":
    sys.exit(main())
