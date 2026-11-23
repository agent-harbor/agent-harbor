#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Run 2 of vuc_c1_brief_coverage: run 1's answers graded again with the
corrected grader prompt (preregistration/run2.md).

    ./run.sh regrade --export results/2026-11-23-gpu-server-001-brief-coverage-run2

It reads run 1's export, refuses it unless its sha256 is the one run2.md
fixes (check_coverage.RUN1_EXPORT_SHA256), and copies every brief, talker
summary, token count and reader answer from it unchanged. Then it grades all
120 answers (60 from the brief, 60 from the summary) with
prompts/grader_run2.txt, using the same model and settings as run 1
(llm.FIXED). It recomputes the exact checks and the scores, and writes
<export>.json and <export>.md. Run 1's files are only read.
check_coverage.py checks the result, including that nothing but the
gradings changed.
"""

from __future__ import annotations

import argparse
import copy
import datetime as dt
import json
import socket
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))

import check_coverage as cc  # noqa: E402
import coverage  # noqa: E402
from llm import SEED, Client  # noqa: E402


def regrade(client: Client, run1: dict, situations: list[dict], log=print) -> list[dict]:
    """Run 1's situations with every answer graded again by the run-2 grader."""
    questions = {q["id"]: q for s in situations for q in s["questions"]}
    prompt = cc.RUN2_FILES["grader_prompt"]
    out = []
    for s in run1["situations"]:
        s2 = copy.deepcopy(s)
        for part in ("primary", "secondary"):
            for r in s2[part]:
                q = questions[r["question_id"]]
                r["grader_run1"] = r["grader"]
                r["grader"] = coverage.grade(client, q["text"], q["key"], r["answer"], prompt_path=prompt)
                r["exact"] = cc.exact_check(r["answer"], q["must_contain"])
                r["answered"] = cc.answered(r["grader"]["verdict"], r["exact"])
        log(f"{s['id']}: answered from the brief {sum(r['answered'] for r in s2['primary'])} of 5 "
            f"(run 1: {sum(r['answered'] for r in s['primary'])})")
        out.append(s2)
    return out


def main(argv=None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--export", required=True, type=Path, help="output path without extension")
    parser.add_argument("--base", default=None, help="the OpenAI-compatible server (default: llm.DEFAULT_BASE)")
    args = parser.parse_args(argv)
    digest = cc.sha256(cc.RUN1_EXPORT)
    if digest != cc.RUN1_EXPORT_SHA256:
        print(f"run 1's export {cc.RUN1_EXPORT} has sha256 {digest}, not the pre-registered "
              f"{cc.RUN1_EXPORT_SHA256}; refusing")
        return 1
    run1 = json.loads(cc.RUN1_EXPORT.read_text())
    client = Client(args.base) if args.base else Client()
    meta = dict(run1["meta"])
    meta.update(
        run=2,
        date=dt.date.today().isoformat(),
        started=dt.datetime.now().astimezone().isoformat(timespec="seconds"),
        host=socket.gethostname().split(".")[0],
        load_1m_start=coverage.load_1m(),
        endpoint=client.base,
        seed=SEED,
        props_start=client.props(),
        prereg_sha256=cc.prereg_hashes(2),
        reused_from={"export": cc.RUN1_EXPORT.name, "sha256": digest,
                     "reused": "briefs, talker summaries, token counts, reader answers"},
        export_name=args.export.name + ".json",
        trial=False,
    )
    situations = regrade(client, run1, cc.load_situations())
    meta.update(finished=dt.datetime.now().astimezone().isoformat(timespec="seconds"), props_end=client.props(),
                load_1m_end=coverage.load_1m())
    meta["props_stable"] = meta["props_start"] == meta["props_end"]
    export = {"schema": cc.SCHEMA, "meta": meta, "situations": situations}
    export["summary"] = cc.summarize(export, cc.load_situations())
    args.export.parent.mkdir(parents=True, exist_ok=True)
    args.export.with_suffix(".json").write_text(json.dumps(export, indent=1, ensure_ascii=False) + "\n")
    args.export.with_suffix(".md").write_text(cc.markdown(export))
    s = export["summary"]
    print(f"done: answered {s['answered']} of {s['questions']}; summaries within the limit "
          f"{s['summaries_within_limit']} of 12; kappa {s['agreement']['kappa']}; "
          f"verdict {'PASS' if s['passed'] else 'FAIL'}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
