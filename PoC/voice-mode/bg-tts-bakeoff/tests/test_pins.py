# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""pins.json against the pre-registration and the D1.8 service pins, and pins.py fill /
verify on real files in a temporary directory. No stubs: the "downloads" are small files
written by the test, whose hub ids are computed the way the hub computes them."""

import copy
import hashlib
import json
import re
import importlib.util

import pytest

import corpus
import pins

P = pins.load()
PREREG = (corpus.HERE / "preregistration.md").read_text(encoding="utf-8")


def test_every_candidate_once():
    assert sorted(P["candidates"]) == sorted(pins.CANDIDATES)


def test_revisions_are_the_preregistered_ones():
    # "`repo` @ `rev`" pairs in the candidates table.
    table = dict(re.findall(r"`([\w.-]+/[\w.-]+)` @ `([0-9a-f]{8,40})`", PREREG))
    for cid, c in P["candidates"].items():
        if cid == "piper":
            continue
        assert c["revision"].startswith(table[c["repo"]]), cid
    assert P["candidates"]["omni-bg"]["base"]["revision"].startswith(table["k2-fsa/OmniVoice"])
    # bgtts: beleata74@3f6ca06b, with the 2026-11-26 test's didodo11@37027a82 recorded as byte-identical.
    b = P["candidates"]["bgtts"]
    assert b["repo"] == "beleata74/BgTTS-38M-V2" and b["prereg_names"]["repo"] == "didodo11/BgTTS-38M-V2"
    assert b["prereg_names"]["revision"].startswith("37027a82") and "37027a82" in PREREG


def test_drama_is_the_operators_int4_server():
    d = P["candidates"]["drama"]
    assert d["repo"] == "fishaudio/drama-3-int4" and d["revision"].startswith("a6f588691a13")
    assert d["server"]["pin"] == "sglang-omni @ 24b313c5f96a (operator's)"
    assert d["generation"]["request"] == {"response_format": "wav", "temperature": 1.0, "top_p": 0.9}
    assert d["seeded"] is False and d["streaming"] is False
    assert all(f["hub_lfs_sha256"] for f in d["files"] if f["path"].endswith((".safetensors", ".pth")))


def _service_pins():
    # The service's pins.py, loaded under another name (this directory has a pins.py of its own).
    spec = importlib.util.spec_from_file_location("bgtts_service_pins", corpus.VOICE / "bg-tts" / "pins.py")
    svc = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(svc)
    return svc


def test_service_pins_are_the_d18_ones():
    svc = _service_pins()
    want = [(u, f"piper-bg/{n}", s) for u, n, s in svc.PINS["piper-bg"]["files"]]
    assert [(f["url"], f["local"], f["sha256"]) for f in P["candidates"]["piper"]["files"]] == want
    # bgtts: the same files and hashes as the call demo's pin, laid out as ../bulgarian/tts.py reads them.
    want = [(u, s) for p in ("bgtts", "miocodec", "wavlm") for u, n, s in svc.PINS[p]["files"] if
            not (p == "miocodec" and n == "README.md")]
    got = P["candidates"]["bgtts"]["files"]
    assert [(f["url"], f["sha256"]) for f in got] == want
    locs = {f["local"] for f in got}
    assert "models/bgtts-38m-v2/checkpoint_inference.pt" in locs
    assert "models/bgtts-38m-v2/codec/model.safetensors" in locs
    assert "torch-home/hub/checkpoints/wavlm_base_plus.pth" in locs


def test_every_candidate_is_filled_for_the_preregistration_commit():
    # The committed pins.json is the filled one (pins.py fill ran against the downloads and
    # checked each file against the hub's record), so no candidate may still wait for a fill.
    # drama is the exception: its weights sit in the operator's own server cache, which the
    # bench checks read-only at run time (preregistration.md § Drama 3), so nothing is filled.
    for cid in P["candidates"]:
        assert pins.run_problems(P, cid) == [], cid
        if cid != "drama":
            assert all(f["sha256"] for f in P["candidates"][cid]["files"]), cid
    assert "blocked" not in P["candidates"]["bgtts"]
    assert P["candidates"]["bgtts"]["seeded"] is True


def test_generation_settings_cite_a_source():
    for cid, c in P["candidates"].items():
        assert c["generation"]["source"], cid
        assert c["card"].startswith("https://huggingface.co/"), cid


def _fake(tmp_path):
    """A one-candidate pins dict whose two files exist under tmp_path/root, with hub ids."""
    root = tmp_path / "root"
    (root / "x").mkdir(parents=True)
    big, small = b"weights" * 100, b'{"a": 1}\n'
    (root / "x" / "w.safetensors").write_bytes(big)
    (root / "x" / "c.json").write_bytes(small)
    files = [{"repo": "o/r", "revision": "f" * 40, "path": "w.safetensors", "local": "x/w.safetensors",
              "hub_lfs_sha256": hashlib.sha256(big).hexdigest(), "hub_git_blob": None, "sha256": None},
             {"repo": "o/r", "revision": "f" * 40, "path": "c.json", "local": "x/c.json", "hub_lfs_sha256": None,
              "hub_git_blob": hashlib.sha1(b"blob %d\0" % len(small) + small).hexdigest(), "sha256": None}]
    return {"candidates": {"zonos": {"files": files}}}, root


def test_fill_writes_hashes_that_match_the_hub(tmp_path):
    p, root = _fake(tmp_path)
    n, problems = pins.fill(p, root, ["zonos"])
    assert (n, problems) == (2, [])
    assert pins.verify(p, "zonos", root)["problems"] == []


def test_fill_refuses_a_download_the_hub_does_not_list_and_writes_nothing(tmp_path):
    p, root = _fake(tmp_path)
    (root / "x" / "c.json").write_bytes(b'{"a": 2}\n')
    n, problems = pins.fill(p, root, ["zonos"])
    assert n == 0 and len(problems) == 1 and "git blob" in problems[0]
    assert all(f["sha256"] is None for f in p["candidates"]["zonos"]["files"])


def test_verify_refuses_a_changed_or_missing_file(tmp_path):
    p, root = _fake(tmp_path)
    pins.fill(p, root, ["zonos"])
    (root / "x" / "w.safetensors").write_bytes(b"other")
    (root / "x" / "c.json").unlink()
    probs = pins.verify(p, "zonos", root)["problems"]
    assert any("pinned" in x for x in probs) and any("missing" in x for x in probs)


def test_verify_cache_records_unreadable_and_refuses_only_a_mismatch(tmp_path):
    p = copy.deepcopy(P)
    d = p["candidates"]["drama"]
    d["files"] = d["files"][:2]
    cache = tmp_path / "hf"
    snap = pins.snapshot_dir(cache, d["repo"], d["revision"])
    rep = pins.verify_cache(p, "drama", cache)  # nothing there: all unreadable, no problem
    assert rep["problems"] == [] and len(rep["unreadable"]) == 2
    snap.mkdir(parents=True)
    (snap / d["files"][0]["path"]).write_bytes(b"not the weights")
    rep = pins.verify_cache(p, "drama", cache)
    assert len(rep["problems"]) == 1 and len(rep["unreadable"]) == 1
    assert rep["files"][d["files"][1]["local"]] == pins.UNREADABLE


def test_cli_verify_prints_a_json_report(tmp_path, capsys):
    p, root = _fake(tmp_path)
    pins.fill(p, root, ["zonos"])
    pf = tmp_path / "pins.json"
    pf.write_text(json.dumps(p))
    assert pins.main(["--pins", str(pf), "verify", "--candidate", "zonos", "--root", str(root), "--json"]) == 0
    rep = json.loads(capsys.readouterr().out)
    assert rep["candidate"] == "zonos" and rep["problems"] == []


@pytest.mark.parametrize("cid", ["zonos", "omni-bg", "higgs", "supertonic"])
def test_local_paths_are_unique_and_under_the_candidate(cid):
    locs = [f["local"] for f in P["candidates"][cid]["files"]]
    assert len(set(locs)) == len(locs) and all(x.startswith(cid + "/") for x in locs)
