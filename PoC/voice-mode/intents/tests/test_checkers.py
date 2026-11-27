# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Tests of the VUC-I1 and VUC-I2 checkers, with their negative controls:
every mutation of a valid export must make the checker fail (exit 1).

Fake: the exports are synthetic, built with the benches' own scoring from
model replies written here (the keyed answer, or a chosen wrong one). The
checkers re-grade stored replies and never call the model, so a synthetic
export exercises them exactly as a measured one does. The pre-registration
commit and manifest are the real ones from git.
"""

import copy
import json
import time

import check_i1_results as chk1
import check_i2_results as chk2
import common as C
import i1_bench as b1
import i1_corpus as c1
import i2_bench as b2
import i2_corpus as c2
import pytest

PREREG1 = C.prereg_commit(c1.MANIFEST)
PREREG2 = C.prereg_commit(c2.MANIFEST)


def i1_run(mode: str, wrong: int = 0, approve: bool = False) -> dict:
    rows = []
    for n, item in enumerate(c1.items()):
        intent = item["intent"] if n >= wrong else ("question" if item["intent"] != "question" else "task")
        raw = json.dumps({"intent": intent, "session": None, "title": "t", "asks_approval": approve})
        rows.append({"id": item["id"], "key": item["key"], "intent": item["intent"], "surface": item["surface"],
                     "text": item["text"], "input": item["text"], "raw": raw, "llm_secs": 1.0,
                     **b1.score_row(item, raw)})
    return {"mode": mode, "meta": {"started": time.time(), "prereg_commit": PREREG1},
            "corpus_sha256": json.loads(c1.MANIFEST.read_text())["corpus_sha256"], "rows": rows,
            "summary": b1.summarize(rows)}


def i1_export(wrong: int = 0) -> dict:
    text, spoken = i1_run("text", approve=True), i1_run("spoken", wrong)
    return b1.build_export(text, spoken, {"meta": {}})


def i1_problems(export: dict) -> list[str]:
    committed, t = chk1.load_prereg(export.get("prereg_commit"))
    return chk1.problems_of(export, committed, json.loads(c1.MANIFEST.read_text()), t)


def test_i1_valid_export_passes(testlog):
    e = i1_export()
    assert i1_problems(e) == []
    assert e["meets_threshold"] and e["runs"]["text"]["summary"]["approval_requests_declined"] == 40


def test_i1_valid_below_threshold_recomputes(testlog):
    e = i1_export(wrong=11)
    assert i1_problems(e) == [] and e["meets_threshold"] is False
    assert e["runs"]["spoken"]["summary"]["accuracy"] == 0.89


I1_MUTATIONS = {
    "flipped verdict": lambda e: e["runs"]["text"]["rows"][0].update(right=False),
    "stored intent": lambda e: e["runs"]["spoken"]["rows"][5].update(parsed_intent="task"),
    "raw reply swapped": lambda e: e["runs"]["text"]["rows"][3].update(
        raw=json.dumps({"intent": "question", "session": None, "title": "t", "asks_approval": False})),
    "draft approved": lambda e: e["runs"]["text"]["rows"][45]["plan"].update(approved=True),
    "row dropped": lambda e: e["runs"]["spoken"]["rows"].pop(),
    "text reworded": lambda e: e["runs"]["text"]["rows"][7].update(text="something else"),
    "key changed": lambda e: e["runs"]["text"]["rows"][7].update(intent="task"),
    "text input not scripted": lambda e: e["runs"]["text"]["rows"][9].update(input="heard"),
    "summary edited": lambda e: e["runs"]["spoken"]["summary"].update(accuracy=0.5),
    "verdict edited": lambda e: e.update(meets_threshold=False),
    "corpus hash": lambda e: e.update(corpus_sha256="0" * 64),
    "threshold": lambda e: e.update(threshold={**e["threshold"], "accuracy_min": 0.5}),
    "prereg commit": lambda e: e.update(prereg_commit="0" * 40),
    "run before prereg": lambda e: e["runs"]["spoken"]["meta"].update(started=0),
    "run missing": lambda e: e["runs"].pop("spoken"),
}


@pytest.mark.parametrize("name", I1_MUTATIONS)
def test_i1_negative_controls(name, testlog):
    e = copy.deepcopy(i1_export())
    I1_MUTATIONS[name](e)
    problems = i1_problems(e)
    testlog(name, problems[:3])
    assert problems


def test_i1_main_exit_codes(tmp_path, testlog):
    for export, code in ((i1_export(), 0), (i1_export(wrong=20), 2)):
        p = tmp_path / "e.json"
        p.write_text(json.dumps(export))
        assert chk1.main([str(p)]) == code
    bad = i1_export()
    bad["runs"]["text"]["rows"][0]["right"] = False
    p.write_text(json.dumps(bad))
    assert chk1.main([str(p)]) == 1


# ---------------------------------------------------------------- I2


def i2_export(wrong: int = 0, slow: float = 2.0) -> dict:
    from test_structuring import perfect_fields

    rows = []
    for n, item in enumerate(c2.items()):
        fields = perfect_fields(item)
        if n < wrong:
            fields["repository"] = None if item["key"]["repository"] else "platform"
            fields["branch"] = None if item["key"]["branch"] else "dev"
            fields["agents"], fields["models"] = (["goose"], ["opus"]) if not item["key"]["agents"] else ([], [])
        raw = json.dumps(fields)
        rows.append({"id": item["id"], "kind": item["kind"], "text": item["text"], "key": item["key"], "raw": raw,
                     "secs": slow, **b2.score_row(item, raw)})
    return {"schema": b2.SCHEMA, "threshold": b2.THRESHOLD,
            "corpus_sha256": json.loads(c2.MANIFEST.read_text())["corpus_sha256"], "prereg_commit": PREREG2,
            "meta": {"started": time.time()}, "rows": rows, "summary": b2.summarize(rows)}


def i2_problems(export: dict) -> list[str]:
    committed, t = chk2.load_prereg(export.get("prereg_commit"))
    return chk2.problems_of(export, committed, json.loads(c2.MANIFEST.read_text()), t)


def test_i2_valid_export_passes(testlog):
    e = i2_export()
    assert i2_problems(e) == [] and e["summary"]["meets_threshold"]
    assert e["summary"]["field_accuracy"] == 1.0 and e["summary"]["invented"] == 0


def test_i2_latency_fails_the_threshold(testlog):
    e = i2_export(slow=12.0)
    assert i2_problems(e) == [] and not e["summary"]["meets_threshold"]


I2_MUTATIONS = {
    "field verdict": lambda e: e["rows"][0]["field_right"].update(branch=False),
    "fields edited": lambda e: e["rows"][2]["fields"].update(repository="infra"),
    "invented hidden": lambda e: (e["rows"][4].update(raw=json.dumps({**json.loads(e["rows"][4]["raw"]),
                                                                       "branch": "made-up"}))),
    "key changed": lambda e: e["rows"][1]["key"].update(repository="platform"),
    "row dropped": lambda e: e["rows"].pop(0),
    "summary": lambda e: e["summary"].update(field_accuracy=0.99),
    "latency": lambda e: e["rows"][3].update(secs=None),
    "corpus hash": lambda e: e.update(corpus_sha256="1" * 64),
    "threshold": lambda e: e.update(threshold={**e["threshold"], "invented_max": 3}),
    "prereg commit": lambda e: e.update(prereg_commit="f" * 40),
    "run before prereg": lambda e: e["meta"].update(started=0),
}


@pytest.mark.parametrize("name", I2_MUTATIONS)
def test_i2_negative_controls(name, testlog):
    e = copy.deepcopy(i2_export())
    I2_MUTATIONS[name](e)
    problems = i2_problems(e)
    testlog(name, problems[:3])
    assert problems


def test_i2_main_exit_codes(tmp_path, testlog):
    p = tmp_path / "e.json"
    for export, code in ((i2_export(), 0), (i2_export(wrong=8), 2)):
        p.write_text(json.dumps(export))
        assert chk2.main([str(p)]) == code
    bad = i2_export()
    bad["summary"]["invented"] = 1
    p.write_text(json.dumps(bad))
    assert chk2.main([str(p)]) == 1
