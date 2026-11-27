# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""prerun_check.py (the validity rule inside the image), listening.py (the
blind sheet, its key and its scoring), prereg.json's own consistency, and
the torch-free parts of integ_decode.py and integ_runner.py.

The pre-run check runs here against temporary directories laid out like
the image (/app, /integ, the Hugging Face snapshot), holding copies of the
registered files: the real check function, real files, no mock. The
compiler and package lookups are replaced (monkeypatch) in the two tests
whose point is that check's failure, because m4's own compiler and
packages are not the image's."""

from __future__ import annotations

import hashlib
import json
import shutil
import subprocess
import wave
from pathlib import Path

import pytest

import integ_analysis as ia
import integ_decode as idc
import integ_runner as ir
import listening
import prerun_check as pc

HERE = Path(ia.HERE)
PREREG, PREREG_SHA = ia.load_prereg()
REMOTE = Path.home() / "vuc-work.noindex/spike/remote-code"


def sha(p: Path) -> str:
    return hashlib.sha256(p.read_bytes()).hexdigest()


def test_prereg_registers_the_files_as_they_are():
    """The registered study sources are the files in this tree (a stale
    hash would fail the pre-run check in the image)."""
    for name, want in PREREG["image"]["study_sources"].items():
        assert sha(HERE / name) == want, name
    repo = HERE.parents[3]
    for rel in PREREG["registered_files"]:
        assert (repo / rel).is_file(), rel
    approved = "approved 2026-11-27 by Zahary Karadjov"
    for status in (PREREG["status"], PREREG["bars"]["status"], PREREG["listening"]["status"]):
        assert status.startswith(approved), status
    assert pc.approval_problems(PREREG) == []
    assert PREREG["decode"]["max_cache_len"] == idc.DEFAULT_MAX_CACHE_LEN


# ---- the pre-run check -----------------------------------------------------------

@pytest.fixture
def image(tmp_path):
    """A tree laid out like the study image, with the registered files."""
    app, study, hf = tmp_path / "app", tmp_path / "integ", tmp_path / "hf"
    app.mkdir()
    study.mkdir()
    commit = PREREG["image"]["talker_sources_commit"].split()[0]
    for name in PREREG["image"]["talker_sources"]:
        r = subprocess.run(["git", "-C", str(HERE), "show", f"{commit}:PoC/voice-mode/talker/{name}"],
                           capture_output=True, check=False)
        if r.returncode != 0:
            pytest.skip(f"the deployed talker's commit {commit} is not in this repository")
        (app / name).write_bytes(r.stdout)
    for name in PREREG["image"]["study_sources"]:
        shutil.copyfile(HERE / name, study / name)
    snap = hf / "hub" / "models--openbmb--MiniCPM-o-4_5" / "snapshots" / PREREG["model"]["revision"]
    snap.mkdir(parents=True)
    for name in ("modeling_minicpmo.py", "utils.py"):
        if not (REMOTE / name).is_file():
            pytest.skip("the model's remote code is not at ~/vuc-work.noindex/spike/remote-code")
        shutil.copyfile(REMOTE / name, snap / name)
    base = [f"sha256:{i:064x}" for i in range(10)]
    env = {"INTEG_BASE_ID": PREREG["image"]["base_id"], "INTEG_BASE_LAYERS": json.dumps(base),
           "INTEG_IMAGE_LAYERS": json.dumps(base + ["sha256:" + "a" * 64, "sha256:" + "b" * 64])}
    return {"app": app, "study": study, "hf": hf, "env": env}


def run_check(image, monkeypatch, prereg=PREREG):
    monkeypatch.setattr(pc.shutil, "which", lambda n: "/usr/bin/cc")
    monkeypatch.setattr(pc.importlib.metadata, "version", lambda p: PREREG["image"]["packages"][p])
    return pc.check(prereg, PREREG_SHA, image["env"], image["app"], image["study"], image["hf"])


def test_prerun_passes_on_the_registered_image(image, monkeypatch):
    r = run_check(image, monkeypatch)
    assert r["ok"], r["problems"]
    assert r["observed"]["prereg_sha256"] == PREREG_SHA


@pytest.mark.parametrize("name,mutate,needle", [
    ("talker source", lambda im: (im["app"] / "minicpm.py").write_text("x"), "minicpm.py"),
    ("study source", lambda im: (im["study"] / "integ_decode.py").write_text("x"), "integ_decode.py"),
    ("base id", lambda im: im["env"].update(INTEG_BASE_ID="sha256:" + "0" * 64), "base image id"),
    ("not built on base", lambda im: im["env"].update(INTEG_IMAGE_LAYERS=json.dumps(["sha256:" + "c" * 64] * 12)),
     "not built on the base"),
    ("layer count", lambda im: im["env"].update(INTEG_IMAGE_LAYERS=json.dumps(
        json.loads(im["env"]["INTEG_BASE_LAYERS"]) + ["sha256:" + "a" * 64])), "adds 1 layers"),
    ("no layers given", lambda im: im["env"].pop("INTEG_IMAGE_LAYERS"), "not given"),
    ("remote code", lambda im: next((im["hf"] / "hub").rglob("utils.py")).write_text("x"), "utils.py"),
])
def test_prerun_negative_controls(image, monkeypatch, name, mutate, needle):
    mutate(image)
    r = run_check(image, monkeypatch)
    assert not r["ok"] and any(needle in p for p in r["problems"]), (name, r["problems"])


@pytest.mark.parametrize("where", ["status", "bars", "listening"])
def test_prerun_refuses_an_unapproved_prereg(image, monkeypatch, where):
    """The negative control: the same image with a proposed (unapproved)
    pre-registration fails the check, whichever status says so."""
    proposed = json.loads(json.dumps(PREREG))
    if where == "status":
        proposed["status"] = "proposed: waits for the operator's approval"
    else:
        proposed[where]["status"] = "proposed"
    r = run_check(image, monkeypatch, proposed)
    assert not r["ok"] and any("not approved" in p for p in r["problems"]), r["problems"]


def test_runner_refuses_an_unapproved_prereg():
    proposed = json.loads(json.dumps(PREREG))
    proposed["bars"]["status"] = "proposed"
    assert any("bars.status" in p for p in pc.approval_problems(proposed))
    del proposed["listening"]["status"]
    assert len(pc.approval_problems(proposed)) == 2


def test_prerun_needs_a_compiler(image, monkeypatch):
    monkeypatch.setattr(pc.importlib.metadata, "version", lambda p: PREREG["image"]["packages"][p])
    monkeypatch.setattr(pc.shutil, "which", lambda n: None)
    r = pc.check(PREREG, PREREG_SHA, image["env"], image["app"], image["study"], image["hf"])
    assert any("C compiler" in p for p in r["problems"])


def test_prerun_checks_package_versions(image, monkeypatch):
    monkeypatch.setattr(pc.shutil, "which", lambda n: "/usr/bin/cc")
    monkeypatch.setattr(pc.importlib.metadata, "version", lambda p: "0.0")
    r = pc.check(PREREG, PREREG_SHA, image["env"], image["app"], image["study"], image["hf"])
    assert any("torch 0.0" in p for p in r["problems"])


def test_prerun_command_names_the_registered_images():
    cmd = ir.prerun_command(PREREG)
    assert PREREG["image"]["tag"] in cmd and PREREG["image"]["base_tag"] in cmd
    assert "{{json .RootFS.Layers}}" in cmd and "/integ/prerun_check.py" in cmd and "--device" not in cmd


# ---- listening ---------------------------------------------------------------------

def fake_run(tmp_path):
    """A raw record's blocks with real WAV files (silence of a length that
    differs per reply)."""
    audio = tmp_path / "audio"
    blocks = []
    for plan in ia.plan_blocks(PREREG):
        replies = []
        for idx in plan["prompt_indices"]:
            r = {"prompt_index": idx, "text": f"Text {idx}.", "wav": f"b{plan['block']}-{plan['arm']}-p{idx}.wav"}
            r["wav_sha256"] = ir.write_wav(audio / r["wav"], b"\0\0" * (100 * plan["block"] + idx))
            replies.append(r)
        blocks.append({"block": plan["block"], "arm": plan["arm"], "replies": replies})
    return {"prereg": PREREG, "prereg_commit": "0" * 40, "blocks": blocks}, audio


def test_sheet_is_blind_and_key_complete(tmp_path):
    raw, audio = fake_run(tmp_path)
    sheet, key = listening.make_sheet(raw, audio, tmp_path / "out", 7)
    assert "eager" not in sheet and "graph" not in sheet and "b1-" not in sheet
    assert len(key["pairs"]) == 10
    codes = [e[s]["code"] for e in key["pairs"] for s in ("x", "y")]
    assert sorted(codes) == [f"c{i:02d}" for i in range(1, 21)]
    for e in key["pairs"]:
        assert {e["x"]["arm"], e["y"]["arm"]} == {"eager", "graph"}
        assert {e["x"]["block"], e["y"]["block"]} == {1, 2}  # the first reply of each arm
        for s in ("x", "y"):
            assert sha(tmp_path / "out" / f"{e[s]['code']}.wav") == e[s]["sha256"]
    sides = {e["x"]["arm"] for e in key["pairs"]}
    assert sides == {"eager", "graph"}, "the X/Y order should vary between pairs"


def fill(sheet: str, rows: dict) -> str:
    out = []
    for line in sheet.splitlines():
        cells = [c.strip() for c in line.strip().strip("|").split("|")]
        if len(cells) == 7 and cells[0].isdigit() and int(cells[0]) in rows:
            b, dx, dy = rows[int(cells[0])]
            cells[4:7] = [b, dx, dy]
            line = "| " + " | ".join(cells) + " |"
        out.append(line)
    return "\n".join(out)


def test_score_counts_and_bar(tmp_path):
    raw, audio = fake_run(tmp_path)
    sheet, key = listening.make_sheet(raw, audio, tmp_path / "out", 7)
    bar = PREREG["listening"]["bar"]
    all_same = fill(sheet, {n: ("same", "", "") for n in range(1, 11)})
    r = listening.score(all_same, key, bar)
    assert r["holds"] and r["counts"]["same"] == 10
    graph_side = {e["pair"]: ("x" if e["x"]["arm"] == "graph" else "y") for e in key["pairs"]}
    rows = {n: ("same", "", "") for n in range(1, 11)}
    rows[3] = ("X", "click at the end", "") if graph_side[3] == "x" else ("Y", "", "click at the end")
    r = listening.score(fill(sheet, rows), key, bar)
    assert r["counts"]["defect_graph_only"] == 1 and not r["holds"]
    rows[3] = ("same", "garbled", "garbled")
    r = listening.score(fill(sheet, rows), key, bar)
    assert r["counts"]["defect_both"] == 1 and r["holds"]
    incomplete = fill(sheet, {n: ("same", "", "") for n in range(1, 10)})
    r = listening.score(incomplete, key, bar)
    assert not r["holds"] and not r["complete"]


def test_score_rejects_a_bad_cell(tmp_path):
    raw, audio = fake_run(tmp_path)
    sheet, key = listening.make_sheet(raw, audio, tmp_path / "out", 7)
    with pytest.raises(ValueError, match="Better"):
        listening.score(fill(sheet, {1: ("maybe", "", "")}), key, PREREG["listening"]["bar"])


def test_sheet_refuses_a_changed_wav(tmp_path):
    raw, audio = fake_run(tmp_path)
    (audio / raw["blocks"][0]["replies"][0]["wav"]).write_bytes(b"x")
    with pytest.raises(ValueError, match="not the WAV"):
        listening.make_sheet(raw, audio, tmp_path / "out", 7)


# ---- torch-free parts of the study module and the runner ----------------------------

def test_arm_control(tmp_path):
    a = idc.ArmControl(tmp_path / "arm")
    with pytest.raises(RuntimeError, match="cannot read"):
        a.read()
    (tmp_path / "arm").write_text("graph\n")
    assert a.read() == "graph"
    (tmp_path / "arm").write_text("fast")
    with pytest.raises(RuntimeError, match="not one of"):
        a.read()
    a.forced = "eager"
    assert a.read() == "eager"


def test_recorder_appends_numbered_lines(tmp_path):
    r = idc.Recorder(tmp_path / "e.jsonl")
    r.write({"event": "a"})
    r.write({"event": "b", "x": 1})
    lines = [json.loads(x) for x in (tmp_path / "e.jsonl").read_text().splitlines()]
    assert [(x["seq"], x["event"]) for x in lines] == [(1, "a"), (2, "b")]


def test_ring():
    assert idc.ring([], 4, 9) == [9, 9, 9, 9]
    assert idc.ring([1, 2], 4, 9) == [1, 2, 9, 9]
    assert idc.ring(list(range(6)), 4, 9) == [4, 5, 2, 3]


def test_runner_arm_and_wav(tmp_path):
    with pytest.raises(ValueError):
        ir.set_arm("nohost", "~/w", "fast")
    h = ir.write_wav(tmp_path / "a.wav", b"\1\0" * 2400)
    with wave.open(str(tmp_path / "a.wav")) as w:
        assert (w.getframerate(), w.getnchannels(), w.getsampwidth(), w.getnframes()) == (24000, 1, 2, 2400)
    assert h == sha(tmp_path / "a.wav")
    assert "{{.Id}}" in ir.PROBE.format(container="vuc-integ") and "vuc-integ" in ir.PROBE.format(container="vuc-integ")
