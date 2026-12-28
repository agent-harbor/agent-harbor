# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The blind listening sheet, reading a filled sheet back, and the copy to the listening device.

The clips are small WAV files the test writes; nothing is played. The only stub is the
command runner of the copy (ssh/scp): the real one would reach the desk device, which these
tests must not touch. It answers `shasum -a 256` with the real hashes of the local files (or a
wrong one), so the verification logic runs for real."""

import csv
import hashlib
import json
import types

import pytest

import corpus
import engines
import listening

CANDS7 = ["bgtts", "drama", "higgs", "omni-bg", "piper", "supertonic", "zonos"]


def test_selection_is_the_preregistered_twelve():
    sel = listening.selected_texts()
    assert len(sel) == 12
    assert [t["set"] for t in sel] == ["everyday"] * 2 + ["question"] * 2 + ["emotion"] * 2 + ["stress"] * 2 + \
        ["mixed"] * 4
    # The two mixed sentences with the most glossary terms: s19 (3), then s07 (2 glossary, 2 terms, first id).
    assert [t["id"] for t in sel[8:10]] == ["s19", "s07"]
    assert len({t["id"] for t in sel}) == 12
    assert [t["id"] for t in sel] == [t["id"] for t in listening.selected_texts()]  # seeded: the same each time


def _wavs(tmp_path, cands, missing=()):
    out = {}
    for c in cands:
        out[c] = {}
        for t in corpus.texts():
            p = tmp_path / "w" / c / f"{t['id']}.wav"
            if (c, t["id"]) in missing:
                out[c][t["id"]] = None
                continue
            p.parent.mkdir(parents=True, exist_ok=True)
            p.write_bytes(engines.wav_bytes((c + t["id"]).encode()[:16].ljust(16, b"\0"), 24000))
            out[c][t["id"]] = p
    return out


def test_sheet_with_seven_candidates(tmp_path):
    sel = listening.selected_texts()
    wavs = _wavs(tmp_path, CANDS7, missing={("drama", sel[0]["id"])})
    marked = {}
    for s in corpus.secondary_texts():
        p = tmp_path / "w" / "omni-bg" / f"{s['id']}.wav"
        p.write_bytes(engines.wav_bytes(b"\x01\x00" * 10, 24000))
        marked[s["id"]] = p
    out, key_path = tmp_path / "listening", tmp_path / "keydir" / listening.KEY
    key = listening.build_sheet(wavs, out, key_path, marked)
    codes = list(key["clips"])
    assert codes == [f"c{n:02d}" for n in range(1, 85)]
    assert not (out / listening.KEY).exists() and key_path.is_file()  # the key is kept apart
    assert sorted((k["candidate"], k["id"]) for k in key["clips"].values()) == \
        sorted((c, t["id"]) for c in CANDS7 for t in sel)
    files = sorted(p.name for p in out.glob("c*.wav"))
    assert len(files) == 83  # one synthesis gave no audio
    for code, k in key["clips"].items():
        if k["file"]:
            assert hashlib.sha256((out / k["file"]).read_bytes()).hexdigest() == k["sha256"]
            assert (out / k["file"]).read_bytes() == wavs[k["candidate"]][k["id"]].read_bytes()
    md = (out / listening.SHEET_MD).read_text()
    for c in CANDS7:
        assert c not in md  # blind
    assert "no audio was produced" in md and "Voice 1 (clip code)" in md
    rows = list(csv.DictReader((out / listening.SHEET_CSV).open()))
    assert len(rows) == 86 and rows[-1]["clip"] == "pick2"
    stress_rows = [r for r in rows[:84] if key["clips"][r["clip"]]["set"] == "stress"]
    assert len(stress_rows) == 14 and all(r["stress_heard"] == "" for r in stress_rows)
    assert len(key["optional"]) == 20 and (out / "optional" / "o01.wav").is_file()
    # The order is the seeded shuffle: the same key again.
    key2 = listening.build_sheet(wavs, tmp_path / "again", tmp_path / "k2.json", marked)
    assert [(k["candidate"], k["id"]) for k in key2["clips"].values()] == \
        [(k["candidate"], k["id"]) for k in key["clips"].values()]


def test_sheet_with_six_candidates(tmp_path):
    key = listening.build_sheet(_wavs(tmp_path, CANDS7[1:]), tmp_path / "l", tmp_path / "k.json")
    assert len(key["clips"]) == 72 and list(key["clips"])[-1] == "c72"


def test_filled_csv_and_markdown_read_back(tmp_path):
    wavs = _wavs(tmp_path, ["piper", "zonos"])
    out = tmp_path / "l"
    key = listening.build_sheet(wavs, out, tmp_path / "k.json")
    rows = list(csv.DictReader((out / listening.SHEET_CSV).open()))
    for r in rows[:-2]:
        r["mos"] = "4"
        if r["stress_heard"] == "":
            r["stress_heard"] = "b"
        if r["feeling_heard"] == "":
            r["feeling_heard"] = "Partly"
    rows[-2]["notes"], rows[-1]["notes"] = "c03", "c07"
    with (tmp_path / "filled.csv").open("w", newline="") as f:
        w = csv.DictWriter(f, fieldnames=listening.CSV_FIELDS)
        w.writeheader()
        w.writerows(rows)
    got, problems = listening.parse_ratings(tmp_path / "filled.csv")
    assert problems == [] and got["picks"] == ["c03", "c07"] and len(got["clips"]) == 24
    stress = [c for c, k in key["clips"].items() if k["set"] == "stress"]
    assert got["clips"][stress[0]]["stress"] == "B" and got["clips"]["c01"]["mos"] == 4
    lines = (out / listening.SHEET_MD).read_text().splitlines()
    i = next(k for k, x in enumerate(lines) if x.startswith("| c01 "))
    assert lines[i].endswith("|  |  |  |  |")
    lines[i] = lines[i][: -len("|  |  |  |  |")] + "| 5 | ? | yes | strike |"
    md = "\n".join(lines)
    md = md.replace("- Voice 1 (clip code): ", "- Voice 1 (clip code): c02")
    (tmp_path / "filled.md").write_text(md)
    got, problems = listening.parse_ratings(tmp_path / "filled.md")
    assert got["clips"]["c01"] == {"notes": "strike", "mos": 5, "stress": "?", "feeling": "yes"}
    assert got["picks"] == ["c02"]


def test_bad_ratings_are_reported(tmp_path):
    (tmp_path / "f.csv").write_text("clip,mos,stress_heard,feeling_heard,notes\nc01,7,C,maybe,\n")
    _, problems = listening.parse_ratings(tmp_path / "f.csv")
    assert len(problems) == 3


def test_remote_path_keeps_the_tilde_unquoted():
    assert listening.remote_path("~/Documents/bg tts") == "~/'Documents/bg tts'"
    assert listening.remote_path("/abs/p") == "/abs/p"


def _files(tmp_path):
    out = []
    for rel in ("listening/c01.wav", "listening/optional/o01.wav", "listening/rating-sheet.md"):
        p = tmp_path / rel.replace("/", "_")
        p.write_bytes(rel.encode())
        out.append((p, rel))
    return out


def test_upload_copies_then_verifies_with_shasum(tmp_path):
    files = _files(tmp_path)
    cmds = []

    def runner(cmd):
        cmds.append(cmd)
        out = ""
        if cmd[0] == "ssh" and "shasum" in cmd[2]:
            out = "".join(f"{hashlib.sha256(p.read_bytes()).hexdigest()}  {rel}\n" for p, rel in files)
        return types.SimpleNamespace(returncode=0, stdout=out)

    rec = listening.upload(files, "desk", listening.LISTEN_DIR, "listening", runner)
    assert rec["verified"] and rec["dest"] == listening.LISTEN_DIR and len(rec["files"]) == 3
    assert cmds[0] == ["ssh", "desk", "mkdir -p ~/bg-tts-bakeoff-2026-12".replace("~/", "~/Documents/")
                       + " ~/Documents/bg-tts-bakeoff-2026-12/listening ~/Documents/bg-tts-bakeoff-2026-12/listening/optional"]
    assert ["scp", "-p", "-q", str(files[0][0]), str(files[2][0]), "desk:~/Documents/bg-tts-bakeoff-2026-12/listening/"] in cmds
    assert all("afplay" not in " ".join(c) and "open " not in " ".join(c) for c in cmds)  # nothing is played


def test_upload_reports_a_mismatch(tmp_path):
    files = _files(tmp_path)

    def runner(cmd):
        out = "".join(f"{'0' * 64}  {rel}\n" for _, rel in files) if "shasum" in cmd[-1] else ""
        return types.SimpleNamespace(returncode=0, stdout=out)

    rec = listening.upload(files, "desk", listening.LISTEN_DIR, "listening", runner)
    assert not rec["verified"] and len(rec["mismatched"]) == 3


def test_upload_stops_when_a_copy_fails(tmp_path):
    rec = listening.upload(_files(tmp_path), "desk", "/x", "by-model",
                           lambda cmd: types.SimpleNamespace(returncode=1 if cmd[0] == "scp" else 0, stdout=""))
    assert rec["verified"] is False and "scp exited 1" in rec["error"]


def test_key_round_trips_through_json(tmp_path):
    key = listening.build_sheet(_wavs(tmp_path, ["piper"]), tmp_path / "l", tmp_path / "k.json")
    assert json.loads((tmp_path / "k.json").read_text()) == key
    with pytest.raises(KeyError):
        listening.build_sheet({"piper": {}}, tmp_path / "l2", tmp_path / "k2.json")
