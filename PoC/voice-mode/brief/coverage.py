#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""vuc_c1_brief_coverage: is a call brief enough to answer the call's questions?

    ./run.sh coverage --export results/2026-11-22-gpu-server-001-brief-coverage

The method is pre-registered in preregistration/judging.md (with the
situations, questions and keys in preregistration/situations.json). For each
of the 12 situations:

1. the writer (writer.py) writes the brief and the talker summary from the
   situation's record alone;
2. the reader (prompts/reader.txt) answers each of the 5 questions from the
   brief alone, one fresh conversation per question;
3. the grader (prompts/grader.txt; in run 3, prompts/grader_run2.txt,
   preregistration/run3.md) grades each answer against the key, and
   check_coverage.exact_check() checks the identifiers and figures;
4. secondary, exploratory: steps 2-3 again with the talker summary in place
   of the brief.

It writes <export>.json (every brief, summary, answer and grading, the
model's identity and the pre-registration hashes), <export>.md (the table,
check_coverage.markdown) and <export>-briefs/<id>.md (each brief with its
summary, to read; not committed, see .gitignore).
check_coverage.py recomputes the score from the JSON.

Nothing is played aloud; there is no audio in this measurement.
"""

from __future__ import annotations

import argparse
import datetime as dt
import json
import os
import re
import socket
import sys
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))

import check_coverage as cc  # noqa: E402
import writer  # noqa: E402
from llm import SEED, Client  # noqa: E402

READER_MAX_TOKENS = 300
GRADER_MAX_TOKENS = 200
NOT_IN_BRIEF = "NOT IN BRIEF"


def read(client: Client, document: str, question: str) -> dict:
    """The reader's answer to one question from `document` alone."""
    system = writer.fill(cc.PREREG_FILES["reader_prompt"].read_text(), brief=document)
    reply = client.chat([{"role": "system", "content": system}, {"role": "user", "content": question}],
                        READER_MAX_TOKENS)
    return {"answer": reply.text.strip(), "finish_reason": reply.finish_reason, "secs": round(reply.secs, 3)}


def parse_grade(text: str) -> dict | None:
    """The first {...} of the grader's reply, if it is the verdict object."""
    match = re.search(r"\{.*\}", text, re.DOTALL)
    if not match:
        return None
    try:
        data = json.loads(match.group(0))
    except json.JSONDecodeError:
        return None
    if not isinstance(data, dict) or data.get("verdict") not in cc.VERDICTS:
        return None
    return {"verdict": data["verdict"], "reason": str(data.get("reason", ""))}


def grade(client: Client, question: str, key: str, answer: str, prompt_path: Path | None = None) -> dict:
    """The grader's verdict; an unparsable reply is retried once, then
    counted `incorrect` and flagged (judging.md, "Model and settings")."""
    text = writer.fill((prompt_path or cc.PREREG_FILES["grader_prompt"]).read_text(), question=question, key=key, answer=answer)
    raw = []
    for _ in range(2):
        reply = client.chat([{"role": "user", "content": text}], GRADER_MAX_TOKENS)
        raw.append(reply.text)
        parsed = parse_grade(reply.text)
        if parsed:
            return dict(parsed, unparsed=False)
    return {"verdict": "incorrect", "reason": "grader reply did not parse", "unparsed": True, "raw": raw}


def judge(client: Client, document: str, situation: dict, grader_prompt: Path | None = None) -> list[dict]:
    """Read and grade the situation's questions against `document`."""
    records = []
    for q in situation["questions"]:
        r = read(client, document, q["text"])
        g = grade(client, q["text"], q["key"], r["answer"], prompt_path=grader_prompt)
        exact = cc.exact_check(r["answer"], q["must_contain"])
        records.append({"question_id": q["id"], "question": q["text"], **r, "grader": g, "exact": exact,
                        "answered": cc.answered(g["verdict"], exact)})
    return records


def run_one(client: Client, situation: dict, tok, log, grader_prompt: Path | None = None) -> dict:
    t0 = time.monotonic()
    out = writer.write(client, situation, tok.talker_item_tokens)
    log(f"{situation['id']}: brief {tok.count(out.markdown)} tokens, summary {out.summary_tokens} tokens "
        f"({out.summary_attempts} attempt(s)), written in {out.secs:.0f}s")
    primary = judge(client, out.markdown, situation, grader_prompt)
    secondary = judge(client, out.summary, situation, grader_prompt)
    log(f"{situation['id']}: answered from the brief {sum(r['answered'] for r in primary)} of {len(primary)}, "
        f"from the summary {sum(r['answered'] for r in secondary)} of {len(secondary)}")
    return {"id": situation["id"], "kind": situation["kind"], "brief_markdown": out.markdown,
            "brief_tokens": tok.count(out.markdown), "summary": out.summary,
            "summary_tokens": out.summary_tokens, "summary_raw_tokens": tok.count(out.summary),
            "within_limit": out.summary_tokens <= cc.THRESHOLD["summary_token_limit"],
            "summary_attempts": out.summary_attempts, "writer_secs": round(out.secs, 1),
            "secs": round(time.monotonic() - t0, 1), "primary": primary, "secondary": secondary}


def load_1m() -> float | None:
    try:
        return os.getloadavg()[0]
    except OSError:
        return None


def main(argv=None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--export", required=True, type=Path,
                        help="output path without extension (results/<date>-<host>-brief-coverage)")
    parser.add_argument("--base", default=None, help="the OpenAI-compatible server (default: llm.DEFAULT_BASE)")
    parser.add_argument("--only", default="", help="comma-separated situation ids (a trial; not a result)")
    parser.add_argument("--run", type=int, choices=(1, 3), default=1,
                        help="1: VUC-C1's first run (grader.txt); 3: VUC-C9's run 3 (preregistration/run3.md: "
                             "Expected questions, grader_run2.txt)")
    parser.add_argument("--situations", type=Path, default=None,
                        help="another situations file, e.g. tests/fixtures/dev-situation.json (a trial; not a result)")
    args = parser.parse_args(argv)
    from tokens import TalkerTokenizer

    trial = bool(args.only or args.situations)
    situations = (json.loads(args.situations.read_text())["situations"] if args.situations
                  else cc.load_situations())
    if args.only:
        wanted = set(args.only.split(","))
        situations = [s for s in situations if s["id"] in wanted]
    client = Client(args.base) if args.base else Client()
    tok = TalkerTokenizer()
    log_path = args.export.parent / f"{args.export.name}.log"
    args.export.parent.mkdir(parents=True, exist_ok=True)

    def log(msg: str) -> None:
        line = f"{dt.datetime.now().isoformat(timespec='seconds')} {msg}"
        print(line, flush=True)
        with log_path.open("a") as f:
            f.write(line + "\n")

    meta = {
        "date": dt.date.today().isoformat(),
        "started": dt.datetime.now().astimezone().isoformat(timespec="seconds"),
        "host": socket.gethostname().split(".")[0],
        "load_1m_start": load_1m(),
        "endpoint": client.base,
        "seed": SEED,
        "props_start": client.props(),
        "run": args.run,
        "prereg_sha256": cc.prereg_hashes(args.run),
        "writer_prompts_sha256": {p.name: cc.sha256(p) for p in sorted((HERE / "prompts").glob("writer_*.txt"))},
        "tokenizer": {"model": "openbmb/MiniCPM-o-4_5", "revision": __import__("tokens").REVISION,
                      "tokenizer_json_sha256": tok.sha256},
        "export_name": args.export.name + ".json",
        "trial": trial,
    }
    log(f"start: {len(situations)} situations; model {meta['props_start']}")
    grader_prompt = cc.run_files(args.run)["grader_prompt"]
    log(f"run {args.run}: grader {grader_prompt.name}")
    results = [run_one(client, s, tok, log, grader_prompt) for s in situations]
    meta.update(finished=dt.datetime.now().astimezone().isoformat(timespec="seconds"), load_1m_end=load_1m(),
                props_end=client.props())
    meta["props_stable"] = meta["props_start"] == meta["props_end"]
    export = {"schema": cc.SCHEMA, "meta": meta, "situations": results}
    if not trial:
        export["summary"] = cc.summarize(export, cc.load_situations())
        args.export.with_suffix(".md").write_text(cc.markdown(export))
    briefs = args.export.parent / f"{args.export.name}-briefs"
    briefs.mkdir(exist_ok=True)
    for r in results:
        (briefs / f"{r['id']}.md").write_text(r["brief_markdown"] + "\n## Talker summary\n\n" + r["summary"] + "\n")
    args.export.with_suffix(".json").write_text(json.dumps(export, indent=1, ensure_ascii=False) + "\n")
    if "summary" in export:
        s = export["summary"]
        log(f"done: answered {s['answered']} of {s['questions']}; summaries within the limit "
            f"{s['summaries_within_limit']} of {len(results)}; verdict {'PASS' if s['passed'] else 'FAIL'}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
