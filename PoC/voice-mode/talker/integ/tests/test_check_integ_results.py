# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""check_integ_results.py: a sound export passes; each kind of tampering
fails it (the negative controls). The export is built from synthetic.py's
raw record; the "committed" pre-registration is prereg.json's own bytes,
passed in as the checker's git lookup would return them, so no git
repository state is assumed."""

from __future__ import annotations

import copy
import hashlib
import json

import synthetic

import check_integ_results as chk
import integ_analysis as ia

COMMITTED = ia.PREREG.read_bytes()


def sound():
    doc = ia.export(synthetic.raw(), "0" * 40)
    return json.loads(json.dumps(doc)), ia.render_md(doc)


def test_sound_export_passes():
    doc, md = sound()
    assert chk.problems(doc, md, None, COMMITTED) == []


def test_tampered_summary_fails():
    doc, md = sound()
    doc["summary"]["arms"]["graph"]["cer"] = 0.5
    assert any("summary" in p for p in chk.problems(doc, md, None, COMMITTED))


def test_tampered_verdict_fails():
    doc, md = sound()
    doc["verdict"]["verdict"] = "fail"
    assert any("verdict" in p for p in chk.problems(doc, md, None, COMMITTED))


def test_hidden_validity_problem_fails():
    doc, md = sound()
    doc["install"]["compiled"] = False  # the raw part says invalid; the stored validity says clean
    found = chk.problems(doc, md, None, COMMITTED)
    assert any("validity" in p for p in found)


def test_tampered_markdown_fails():
    doc, md = sound()
    assert any("markdown" in p for p in chk.problems(doc, md.replace("**pass**", "**fail**"), None, COMMITTED))


def test_other_prereg_fails():
    doc, md = sound()
    other = json.loads(COMMITTED)
    other["bars"]["cer_margin_max"] = 0.5
    raw = json.dumps(other).encode()
    found = chk.problems(doc, md, None, raw)
    assert any("sha256" in p for p in found) and any("differs" in p for p in found)


def test_missing_commit_fails():
    doc, md = sound()
    assert any("has no" in p for p in chk.problems(doc, md, None, None))


def test_audio_hashes(tmp_path):
    doc, md = sound()
    blk = doc["blocks"][0]
    for r in blk["replies"]:
        (tmp_path / r["wav"]).write_bytes(r["wav"].encode())  # synthetic.py hashes the name as the content
    for b in doc["blocks"][1:]:
        for r in b["replies"]:
            (tmp_path / r["wav"]).write_bytes(r["wav"].encode())
    assert chk.problems(doc, md, tmp_path, COMMITTED) == []
    first = blk["replies"][0]["wav"]
    (tmp_path / first).write_bytes(b"other audio")
    assert any(first in p for p in chk.problems(doc, md, tmp_path, COMMITTED))


def test_unrecomputable_export_fails():
    doc, md = sound()
    bad = copy.deepcopy(doc)
    del bad["blocks"][0]["replies"][0]["chunks"]
    assert any("recompute" in p for p in chk.problems(bad, md, None, COMMITTED))
    assert hashlib.sha256(COMMITTED).hexdigest() == doc["prereg_sha256"]
