# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The talker CPU-weight A/B (talker_cpushares_ab.py) and its check
(check_talker_ab_results.py).

- parse_talker_log(): reply lines with their profile lines, a reply with no
  audio, and pairing (a profile belongs to the next reply line only).
- rtf_of(), client_stalls(), quantile(), bootstrap_diff(): the registered
  definitions on hand-computed cases.
- verdict(): passes on the bar exactly, fails on each of its conditions.
- parse_probe() on the probe's real output shape; set_shares() refuses an
  unregistered value before it reaches ssh.
- check() on a synthetic complete export: it passes, and each mutation (the
  negative controls) fails with its own problem.
- git_problems() on this checkout: the real pre-registration commit passes,
  a bogus commit and a run older than the commit fail.

Each test writes its own log (tests/testlog.py); on success little is printed.

Doubles, and why each is justified:
- A synthetic export (make_export) for the analysis and checker tests: a
  real export needs eight blocks of replies from gpu-server-002's talker
  under the driver's gpu2 lock (about ten minutes, and a --cpu-shares change
  on a shared host), which a unit test must not do. Its log lines are in
  the exact format server.py and minicpm.py log (checked against the real
  lines quoted in test_parse_real_lines), and its chunk arrivals have the
  shape one_reply records.
- No ssh in set_shares' test: the guard under test runs before any ssh.
"""

from __future__ import annotations

import copy
import json
import subprocess

import pytest

import check_talker_ab_results as check
import talker_cpushares_ab as ab
from testlog import testlog  # noqa: F401 - the per-test log file (autouse fixture)

REAL_LINES = [
    "2026-11-26 15:31:23,448 talker.minicpm INFO profile: llm 0.27s/1, tts 0.53s/46, token2wav 0.54s/4",
    "2026-11-26 15:31:23,448 talker.minicpm INFO profile, first chunk: llm 0.275s/1, tts 0.144s/14, token2wav 0.090s/1",
    "2026-11-26 15:31:23,450 talker INFO response resp_f7348648f6e64e38b906 completed: first text 0.68s, "
    "first audio 0.68s, done 1.52s, audio 1.83s, rss 12218 MB :: 'Hello! How can I help you today?'",
]


def test_parse_real_lines(testlog):
    got = ab.parse_talker_log(REAL_LINES)
    testlog(got)
    r = got["resp_f7348648f6e64e38b906"]
    assert (r["status"], r["first_audio"], r["done"], r["audio"]) == ("completed", 0.68, 1.52, 1.83)
    assert r["profile"]["tts"] == {"secs": 0.53, "n": 46}
    assert r["profile_first"]["token2wav"] == {"secs": 0.09, "n": 1}
    assert all(ab.is_evidence_line(x) for x in REAL_LINES)
    assert not ab.is_evidence_line("2026-11-26 15:25:37,534 talker INFO model ready (minicpm-o-4.5), rss 12218 MB")


def test_profile_pairs_with_the_next_reply_only(testlog):
    lines = [REAL_LINES[0], REAL_LINES[2],
             "2026-11-26 15:32:00,000 talker INFO response resp_2 cancelled: first text -, first audio -, "
             "done 0.30s, audio 0.00s, rss 12218 MB :: ''"]
    got = ab.parse_talker_log(lines)
    testlog(got)
    assert got["resp_f7348648f6e64e38b906"]["profile_first"] is None
    assert got["resp_2"]["profile"] is None and got["resp_2"]["first_audio"] is None
    assert ab.rtf_of(0.0, None, 0.3) is None


def test_definitions(testlog):
    assert ab.rtf_of(3.0, 1.0, 3.0) == 1.5
    assert ab.rtf_of(1.0, 1.0, 1.0) is None
    # arrives at 0, plays 0.5 s; next arrives 0.6 (0.1 late: a stall); next 0.9 (playout to 1.1: no stall)
    assert ab.client_stalls([[0.0, 0.5], [0.6, 0.5], [0.9, 0.5]]) == (1, 0.1)
    assert ab.client_stalls([[0.0, 0.5], [0.52, 0.5]]) == (0, 0.0)  # within the 0.02 s slack
    assert ab.quantile([1, 2, 3, 4], 0.1) == pytest.approx(1.3)
    assert ab.quantile([5], 0.1) == 5
    assert ab.quantile([], 0.5) is None
    d = ab.bootstrap_diff([1.0] * 20, [2.0] * 20, 0.5, 200, 1234)
    testlog(d)
    assert d == {"diff": 1.0, "ci95": [1.0, 1.0]}
    assert ab.bootstrap_diff([1, 2, 3], [2, 3, 4], 0.5, 500, 1234) == ab.bootstrap_diff([1, 2, 3], [2, 3, 4], 0.5,
                                                                                         500, 1234)


def test_parse_probe_and_set_shares_guard(testlog):
    out = ("id abc\nshares 8192\nstarted 2026-11-26T15:25:05.64Z\nweight 532\n"
           "psi some avg10=0.00 avg60=0.04 avg300=0.01 total=294047\n"
           "psi full avg10=0.00 avg60=0.04 avg300=0.00 total=255261\nusage_usec 33048514\n"
           "load 19.92 18.70 19.29 17/3445 3412420\nnow 1795707081.85\n")
    p = ab.parse_probe(out)
    testlog(p)
    assert p["psi_some_total"] == 294047 and p["weight"] == 532 and p["load"] == [19.92, 18.7, 19.29]
    with pytest.raises(ValueError):
        ab.parse_probe("id abc\n")
    with pytest.raises(ValueError):
        ab.set_shares("no-such-host.invalid", 4096)


# --------------------------------------------------------------------------
# a synthetic export
# --------------------------------------------------------------------------


def make_export(rtf_a: float = 0.6, rtf_b: float = 1.6) -> dict:
    """An export with the registered blocks; each reply has 3.0 s of audio,
    first audio 1.0 s and the rtf of its arm (varied a little per reply)."""
    prereg, sha = ab.load_prereg()
    prompts, _ = ab.fixture_prompts()
    cid, started = "c" * 64, "2026-11-26T15:25:05Z"

    def cg(t, k):
        return {"id": cid, "shares": 0, "started": started, "weight": 0, "psi_some_total": 1000 * k,
                "psi_full_total": 500 * k, "usage_usec": 4000 * k, "load": [20.0, 20.0, 20.0], "now": t}

    blocks, lines, k = [], [], 0
    for plan in ab.plan_blocks(prereg):
        replies = []
        for j, idx in enumerate(plan["prompt_indices"]):
            k += 1
            rtf = (rtf_a if plan["arm"] == "A" else rtf_b) + 0.01 * j
            done = round(1.0 + 3.0 / rtf, 2)
            rid = f"resp_{k:03d}"
            lines += [f"2026-11-26 16:00:{k:02d},000 talker.minicpm INFO profile: llm 0.30s/2, tts 1.50s/75, "
                      f"token2wav 0.60s/6",
                      f"2026-11-26 16:00:{k:02d},000 talker.minicpm INFO profile, first chunk: llm 0.300s/1, "
                      f"tts 0.200s/14, token2wav 0.090s/1",
                      f"2026-11-26 16:00:{k:02d},001 talker INFO response {rid} completed: first text 1.00s, "
                      f"first audio 1.00s, done {done:.2f}s, audio 3.00s, rss 12218 MB :: 'x'"]
            chunks = [[1.05, 0.56], [1.4, 0.48], [1.8, 0.48], [2.2, 0.48], [2.6, 0.5], [3.0, 0.5]]
            replies.append({"prompt": prompts[idx], "prompt_index": idx, "rid": rid, "status": "completed",
                            "text": "x", "chunks": chunks, "done_client": 3.2})
        blocks.append({"block": plan["block"], "arm": plan["arm"], "lock_held_by_driver": True,
                       "lock_owner": "voice-campaign x (driver holds)",
                       "health_before": {"clients": 0, "sources": prereg["talker"]["sources"]},
                       "shares_inspected": plan["cpu_shares"], "cpu_weight": 100 if plan["arm"] == "A" else 532,
                       "replies": replies, "cgroup_start": cg(100.0 * k, k), "cgroup_end": cg(100.0 * k + 40, k + 9),
                       "load_samples": [[100.0 * k, 20.0 + j, 19.0, 18.0] for j in range(8)], "clients_max": 1,
                       "warmup": {"rid": f"w{k}"}})
    final = dict(cg(9999.0, 99), shares=8192, weight=532)
    doc = {"schema": ab.SCHEMA, "prereg": prereg, "prereg_sha256": sha,
           "prereg_commit": "0" * 40, "client_host": "m4", "started": "2026-11-26T16:00:00Z",
           "ended": "2026-11-26T16:10:00Z", "container_start": cg(0.0, 0), "blocks": blocks,
           "final": final, "log_lines": lines}
    return ab.finish(json.loads(json.dumps(doc)))


def _check(doc, md=None):
    return check.check(doc, ab.render_md(doc) if md is None else md, use_git=False)


def test_synthetic_export_passes(testlog):
    doc = make_export()
    problems = _check(doc)
    testlog(problems, doc["verdict"])
    assert problems == []
    assert doc["verdict"]["pass"] and not doc["verdict"]["d_indicated"]
    assert doc["summary"]["arms"]["A"]["rtf"]["median"] == pytest.approx(0.62, abs=0.01)
    assert doc["summary"]["comparison"]["median"]["diff"] > 0.9


def test_slow_b_fails_and_indicates_d(testlog):
    doc = make_export(rtf_b=0.9)
    testlog(doc["verdict"])
    assert not doc["verdict"]["pass"] and doc["verdict"]["d_indicated"]
    assert _check(doc) == []  # a FAIL verdict is still a consistent export
    doc = make_export(rtf_b=1.1)
    assert doc["verdict"]["pass"] and doc["verdict"]["d_indicated"]


def _mutations():
    def log_done(d):
        i = next(i for i, x in enumerate(d["log_lines"]) if "resp_007 " in x)
        d["log_lines"][i] = d["log_lines"][i].replace("done ", "done 9")

    def stall(d):
        d["blocks"][1]["replies"][0]["chunks"][3][0] = 9.0

    def order(d):
        d["blocks"][0], d["blocks"][1] = d["blocks"][1], d["blocks"][0]

    def prereg_bar(d):
        d["prereg"]["pass_bar"]["rtf_p10_min"] = 0.5

    def final(d):
        d["final"]["shares"] = 1024

    def prompt(d):
        d["blocks"][2]["replies"][1]["prompt"] = "Tell me a joke."

    def lost_line(d):
        d["log_lines"] = [x for x in d["log_lines"] if "resp_012 " not in x]

    def flipped(d):
        d["verdict"]["pass"] = not d["verdict"]["pass"]

    def shares(d):
        d["blocks"][3]["shares_inspected"] = 1024

    def lock(d):
        d["blocks"][4]["lock_held_by_driver"] = False

    def clients(d):
        d["blocks"][5]["clients_max"] = 2

    def summary_psi(d):
        d["summary"]["arms"]["B"]["psi_some_s"] += 1

    def schema(d):
        d["schema"] = "other"

    return {"log_done": log_done, "stall": stall, "order": order, "prereg_bar": prereg_bar, "final": final,
            "prompt": prompt, "lost_line": lost_line, "flipped": flipped, "shares": shares, "lock": lock,
            "clients": clients, "summary_psi": summary_psi, "schema": schema}


@pytest.mark.parametrize("name", sorted(_mutations()))
def test_negative_controls(name, testlog):
    doc = make_export()
    md = ab.render_md(doc)
    bad = copy.deepcopy(doc)
    _mutations()[name](bad)
    problems = check.check(bad, md, use_git=False)
    testlog(name, problems)
    assert problems, f"mutation {name} passed the checker"


def test_markdown_mutations(testlog):
    doc = make_export()
    md = ab.render_md(doc) + "\n## Discussion\n\nhand-written notes below the marker are free\n"
    assert _check(doc, md) == []
    bad = md.replace("**Verdict: PASS**", "**Verdict: FAIL**")
    problems = _check(doc, bad)
    testlog(problems)
    assert problems
    assert _check(doc, md.replace(ab.GENERATED_END, ""))
    # prettier's table padding is not a difference
    padded = md.replace("| --- | --- | --- |", "| ------ | ------------ | ------------ |").replace(
        "| replies completed |", "| replies completed      |")
    assert padded != md and _check(doc, padded) == []


def _prereg_commit() -> str:
    r = subprocess.run(["git", "-C", str(check.REPO), "log", "--format=%H", "--diff-filter=A", "--",
                        ab.PREREG_REL], capture_output=True, text=True, check=False)
    return r.stdout.split()[-1] if r.returncode == 0 and r.stdout.split() else ""


def test_git_problems_on_this_checkout(testlog):
    sha = _prereg_commit()
    if not sha:
        pytest.skip("not a checkout that has the pre-registration commit")
    _, digest = ab.load_prereg()
    good = {"prereg_commit": sha, "prereg_sha256": digest, "started": "2099-01-01T00:00:00Z"}
    assert check.git_problems(good) == []
    early = dict(good, started="2026-01-01T00:00:00Z")
    bogus = dict(good, prereg_commit="0" * 40)
    other = dict(good, prereg_sha256="f" * 64)
    for d in (early, bogus, other):
        p = check.git_problems(d)
        testlog(p)
        assert p
