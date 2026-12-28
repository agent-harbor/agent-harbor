# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The bench's run, refusals and round trip.

Why stubs, and only these:
- the TTS server and voice-stt are local HTTP servers (conftest.http_stub): the real ones
  run on the executors, which these tests must not touch. The bench's own HTTP clients, WAV
  writing, hashing, retries and resampling (afconvert, or ffmpeg on Linux) run for real;
- the host-load and nvidia-smi commands, and the verify command, go through the injectable
  runner/probe callables, because the real ones run over ssh on an executor. Their outputs
  are the real formats (/proc/loadavg, uptime, nvidia-smi's CSV, pins.py's JSON report).
The pre-registration check runs real git on a temporary repository, and the lock check on
temporary directories; nothing takes or releases a real lock."""

import copy
import hashlib
import json
import shutil
import subprocess
import types
from pathlib import Path

import pytest

import bench
import corpus
import engines
import pins
from conftest import reply

P = pins.load()


def test_parse_load_formats():
    assert bench.parse_load("0.52 0.58 0.59 1/123 4567\n") == 0.52
    assert bench.parse_load(" 10:01  up 3 days, load average: 3.10, 2.00, 1.00") == 3.10
    assert bench.parse_load("10:01  up 3 days, 2 users, load averages: 4.25 3.1 2.9") == 4.25
    assert bench.parse_load("garbage") is None


def test_parse_nvidia():
    out = "0, 20123, 24576\n1, 15, 24576\n"
    assert bench.parse_nvidia(out) == [{"index": 0, "memory_used_mib": 20123, "memory_total_mib": 24576},
                                       {"index": 1, "memory_used_mib": 15, "memory_total_mib": 24576}]


def test_lock_problems(tmp_path):
    lock = tmp_path / "gpu2-lock"
    assert "does not exist" in bench.lock_problems(lock)[0]
    lock.mkdir()
    assert "cannot tell" in bench.lock_problems(lock)[0]
    (tmp_path / "gpu2-lock.owner").write_text("voice-call window 2026-12-02\n")
    assert "not 'bgtts'" in bench.lock_problems(lock)[0]
    (tmp_path / "gpu2-lock.owner").write_text("bgtts bake-off\n")
    assert bench.lock_problems(lock) == []
    assert lock.is_dir()  # read only: never taken or released


def _git(root, *args):
    subprocess.run(["git", "-C", str(root), *args], check=True, capture_output=True)


def test_prereg_problems_on_a_real_repository(tmp_path):
    _git(tmp_path, "init", "-q")
    _git(tmp_path, "config", "user.email", "t@example.invalid")
    _git(tmp_path, "config", "user.name", "t")
    (tmp_path / "a.txt").write_text("design\n")
    (tmp_path / "b.py").write_text("code\n")
    _git(tmp_path, "add", ".")
    _git(tmp_path, "commit", "-qm", "prereg")
    sha = subprocess.run(["git", "-C", str(tmp_path), "rev-parse", "HEAD"], capture_output=True, text=True).stdout.strip()
    files = ("a.txt", "b.py")
    assert bench.prereg_problems(sha, files, tmp_path) == []
    (tmp_path / "b.py").write_text("changed\n")
    assert bench.prereg_problems(sha, files, tmp_path) == [f"b.py changed since the pre-registration commit {sha[:12]}"]
    assert "not in" in bench.prereg_problems(sha, ("c.md",), tmp_path)[0]
    assert "not an ancestor" in bench.prereg_problems("0" * 40, files, tmp_path)[0]
    assert bench.prereg_problems(None, files, tmp_path) == ["no pre-registration commit given"]


def _commit(root, msg):
    _git(root, "add", ".")
    _git(root, "commit", "-qm", msg)
    return subprocess.run(["git", "-C", str(root), "rev-parse", "HEAD"], capture_output=True, text=True).stdout.strip()


def test_records_are_checked_at_their_recorded_head(tmp_path):
    """A run recorded the HEAD it ran at. Later commits change a frozen shared file (as other work
    does to ../bulgarian): the work-tree check refuses, the check at the recorded head does not;
    a run at a head whose frozen files differ, or at a head outside the history, is refused."""
    _git(tmp_path, "init", "-q")
    _git(tmp_path, "config", "user.email", "t@example.invalid")
    _git(tmp_path, "config", "user.name", "t")
    (tmp_path / "a.txt").write_text("design\n")
    (tmp_path / "shared.py").write_text("code\n")
    sha = _commit(tmp_path, "prereg")
    (tmp_path / "notes.md").write_text("unfrozen\n")
    ran_at = _commit(tmp_path, "the run's head")
    files = ("a.txt", "shared.py")
    (tmp_path / "shared.py").write_text("later work\n")
    later = _commit(tmp_path, "later work on a shared file")
    assert bench.prereg_problems(sha, files, tmp_path) == [f"shared.py changed since the pre-registration commit {sha[:12]}"]
    runs = [{"candidate": "piper", "head": ran_at}, {"candidate": "bgtts", "head": sha}]
    assert bench.recorded_prereg_problems(runs, sha, files, tmp_path) == []
    assert bench.recorded_prereg_problems([{"candidate": "zonos", "head": later}], sha, files, tmp_path) == [
        f"shared.py at the recorded head {later[:12]} differs from the pre-registration commit {sha[:12]}"]
    assert bench.recorded_prereg_problems([{"candidate": "zonos"}], sha, files, tmp_path) == [
        "zonos: the run recorded no head"]
    assert "not an ancestor of HEAD" in bench.recorded_prereg_problems(
        [{"candidate": "zonos", "head": "0" * 40}], sha, files, tmp_path)[0]
    # the frozen files as at the pre-registration commit, but in a commit with no parent, joined in
    side = subprocess.run(["git", "-C", str(tmp_path), "commit-tree", f"{sha}^{{tree}}", "-m", "unrelated"],
                          capture_output=True, text=True, check=True).stdout.strip()
    _git(tmp_path, "merge", "-q", "--allow-unrelated-histories", "-s", "ours", "-m", "join", side)
    assert bench.recorded_prereg_problems([{"candidate": "zonos", "head": side}], sha, files, tmp_path) == [
        f"the recorded head {side[:12]} does not contain the pre-registration commit {sha[:12]}"]
    assert bench.recorded_prereg_problems([], sha, files, tmp_path) == [
        f"shared.py changed since the pre-registration commit {sha[:12]}"]


def test_preregistered_files_exist():
    for rel in bench.PREREGISTERED:
        assert (bench.HERE / rel).is_file(), rel


def _wav_server(http_stub, fail_first=0, empty_ids=()):
    """A whole-WAV server (the bg-tts / own-wrapper shape) whose audio length depends on the text."""
    state = {"n": 0}

    def handle(method, path, body, h):
        if method == "GET":
            return reply(h, 200, b'{"status": "healthy"}')
        state["n"] += 1
        if state["n"] <= fail_first:
            return reply(h, 503, b'{"error": "loading"}')
        text = json.loads(body).get("input") or json.loads(body).get("text")
        frames = 0 if text in empty_ids else 2400 * (1 + len(text) % 5)
        reply(h, 200, engines.wav_bytes(b"\x03\x00" * frames, 24000), "audio/wav")
    return http_stub(handle)


def _probes(log):
    def load():
        log.append("load")
        return {"at": 0, "load1": 1.5}

    def gpu():
        return {"at": 0, "gpus": [{"index": 0, "memory_used_mib": 900 + len(log), "memory_total_mib": 24576}]}
    return {"load": load, "gpu": gpu}


def test_run_candidate_records_everything(http_stub, tmp_path, monkeypatch):
    monkeypatch.setattr(bench.time, "sleep", lambda s: None)  # the 2 s retry pause
    texts = corpus.texts()
    url, seen = _wav_server(http_stub, fail_first=1, empty_ids={texts[3]["text"]})
    calls = []
    a = engines.make("supertonic", url, P)
    rec = bench.run_candidate(a, "supertonic", texts, tmp_path, True, _probes(calls), log=lambda *x: None)
    assert rec["health"]["body"] == {"status": "healthy"}
    assert len(rec["warmups"]) == 3 and rec["warmups"][0]["ok"]  # the first warm-up was retried once
    assert [s["after_syntheses"] for s in rec["samples"]] == [0, 25, 50, 75, 100]
    items = rec["items"]
    assert [i["id"] for i in items] == [t["id"] for t in texts]
    assert [i["seed"] for i in items] == [20261130 + k for k in range(100)]
    assert items[3]["wav"] is None and items[3]["audio_s"] == 0 and items[3]["rtf"] is None
    i0 = items[0]
    p = tmp_path / i0["wav"]
    assert hashlib.sha256(p.read_bytes()).hexdigest() == i0["sha256"]
    assert abs(i0["rtf"] - i0["total_s"] / i0["audio_s"]) < 1e-3 and i0["streamed"] is False
    posts = [json.loads(s["body"]) for s in seen if s["method"] == "POST"]
    assert posts[-1] == {"text": texts[-1]["text"], "seed": 20261130 + 99}


def test_failure_twice_is_recorded_not_raised(http_stub, tmp_path, monkeypatch):
    monkeypatch.setattr(bench.time, "sleep", lambda s: None)
    url, _ = http_stub(lambda m, p, b, h: reply(h, 500, b'{"error": "x"}'))
    r = bench.synth_once_retry(engines.make("piper", url, P), "Текст.", None)
    assert r["attempts"] == 2 and "HTTP 500" in r["error"] and r["pcm"] == b""


def _args(**kw):
    base = dict(candidate="piper", url="http://127.0.0.1:9", out="unused.json", prereg_commit=None, lock=None,
                lock_owner_cmd=None, go_file=None, expect_lock_owner=None, verify_cmd=None, load_cmd="cat /proc/loadavg", gpu_cmd=None, gpus=None,
                executor=None, reference=None, reference_text=None, reference_server_path=None,
                wav_root="unused", dev=None)
    base.update(kw)
    return types.SimpleNamespace(**base)


def _runner(outputs):
    def run(cmd, timeout=60):  # the real run_command's signature (verify passes a longer timeout)
        out = outputs.get(cmd, "")
        return types.SimpleNamespace(returncode=0, stdout=out, stderr="")
    return run


def test_run_refuses_without_lock_verify_or_prereg(capsys):
    assert bench.cmd_run(_args(), runner=_runner({})) == bench.REFUSED_EXIT
    err = capsys.readouterr().err
    assert "--lock" in err and "--verify-cmd" in err and "no pre-registration commit" in err


def test_run_refuses_unfilled_pins(capsys, monkeypatch):
    # The committed pins.json is filled, so this test unfills one candidate in a copy.
    unfilled = copy.deepcopy(P)
    for f in unfilled["candidates"]["zonos"]["files"]:
        f["sha256"] = None
    monkeypatch.setattr(bench.pinsmod, "load", lambda *a, **k: unfilled)
    bench.cmd_run(_args(candidate="zonos", dev=2, lock_owner_cmd="owner", verify_cmd="v", gpu_cmd="g"),
                  runner=_runner({"owner": "bgtts\n"}))
    assert "FILLED AT FETCH" in capsys.readouterr().err


def _drama_args(tmp_path, **kw):
    ref = tmp_path / "daria.wav"
    ref.write_bytes(engines.wav_bytes(b"\x00\x00" * 100, 24000))
    (tmp_path / "daria.txt").write_text("Добър ден.\n")
    go = tmp_path / "go"
    go.write_text("go 2026-12-02 voice-mgr\n")
    base = dict(candidate="drama", url="http://127.0.0.1:9", dev=2, lock_owner_cmd="owner", verify_cmd="v",
                gpu_cmd="g", gpus="0,1", go_file=str(go), expect_lock_owner="drama-agent",
                reference=str(ref), reference_text=str(tmp_path / "daria.txt"),
                reference_server_path="/srv/bakeoff/daria.wav", wav_root=str(tmp_path / "wavs"))
    base.update(kw)
    return _args(**base)


def _drama_report():
    return json.dumps({"candidate": "drama", "files": {f["local"]: pins.UNREADABLE
                                                        for f in P["candidates"]["drama"]["files"]},
                       "problems": [], "unreadable": ["all"]})


@pytest.mark.parametrize("change, owner, expect", [
    ({"go_file": None}, "drama-agent window", "--go-file PATH"),
    ({"go_file": "/nonexistent/go"}, "drama-agent window", "does not exist"),
    ({"expect_lock_owner": None}, "drama-agent window", "--expect-lock-owner"),
    ({}, "", "not held"),
    ({}, "bgtts bake-off", "never takes it"),
    ({}, "someone-else", "not by 'drama-agent'"),
    ({"lock_owner_cmd": None}, "drama-agent", "give --lock-owner-cmd"),
])
def test_drama_window_refusals(tmp_path, capsys, change, owner, expect):
    a = _drama_args(tmp_path, **change)
    rc = bench.cmd_run(a, runner=_runner({"owner": owner, "v": _drama_report()}))
    assert rc == bench.REFUSED_EXIT and expect in capsys.readouterr().err


def test_drama_dev_run_records_the_window(http_stub, tmp_path):
    wav = engines.wav_bytes(b"\x01\x00" * 4410, 44100)

    def handle(method, path, body, h):
        if method == "GET":
            return reply(h, 200, b'{"status": "healthy"}')
        reply(h, 200, wav, "audio/wav")

    url, seen = http_stub(handle)
    out = tmp_path / "raw.json"
    a = _drama_args(tmp_path, url=url, out=str(out))
    rc = bench.cmd_run(a, runner=_runner({"owner": "drama-agent window 2026-12-02", "v": _drama_report(),
                                          "cat /proc/loadavg": "1.0 1.0 1.0 1/2 3",
                                          "g": "0, 10400, 24576\n1, 10500, 24576\n"}), out=lambda *x: None)
    assert rc == 0
    raw = json.loads(out.read_text())
    assert raw["lock_owner"] == "drama-agent window 2026-12-02"
    assert raw["go_file"] == {"path": str(Path(a.go_file).resolve()),
                              "sha256": hashlib.sha256(Path(a.go_file).read_bytes()).hexdigest()}
    assert raw["health"] == {"status": 200, "body": {"status": "healthy"}}
    assert all(i["seed"] is None and i["streamed"] is False for i in raw["items"])
    assert raw["samples"][0]["gpu"]["gpus"][1]["memory_used_mib"] == 10500
    post = json.loads([s for s in seen if s["method"] == "POST"][-1]["body"])
    assert post["references"] == [{"audio_path": "/srv/bakeoff/daria.wav", "text": "Добър ден."}]


def test_run_refuses_a_verify_report_that_differs(capsys):
    rep = {"candidate": "piper", "files": {f["local"]: f["sha256"] for f in P["candidates"]["piper"]["files"]},
           "problems": [], "unreadable": []}
    rep["files"]["piper-bg/MODEL_CARD"] = "0" * 64
    bench.cmd_run(_args(dev=2, lock_owner_cmd="owner", verify_cmd="v"),
                  runner=_runner({"owner": "bgtts", "v": json.dumps(rep)}))
    assert "piper-bg/MODEL_CARD sha256" in capsys.readouterr().err


def test_drama_unreadable_weights_do_not_refuse_but_a_mismatch_does():
    files = P["candidates"]["drama"]["files"]
    rep = {"candidate": "drama", "files": {f["local"]: pins.UNREADABLE for f in files}, "problems": [],
           "unreadable": ["all"]}
    assert bench.verify_report_problems(rep, P, "drama") == []
    rep["files"][files[0]["local"]] = "1" * 64
    assert len(bench.verify_report_problems(rep, P, "drama")) == 1


def test_dev_run_of_piper_end_to_end(http_stub, tmp_path):
    url, _ = _wav_server(http_stub)
    rep = {"candidate": "piper", "files": {f["local"]: f["sha256"] for f in P["candidates"]["piper"]["files"]},
           "problems": [], "unreadable": []}
    out = tmp_path / "raw.json"
    rc = bench.cmd_run(_args(url=url, out=str(out), dev=3, lock_owner_cmd="owner", verify_cmd="v",
                             wav_root=str(tmp_path / "wavs")),
                       runner=_runner({"owner": "bgtts bake-off", "v": json.dumps(rep),
                                       "cat /proc/loadavg": "0.25 0.2 0.1 1/2 3"}), out=lambda *x: None)
    assert rc == 0
    raw = json.loads(out.read_text())
    assert raw["mode"] == "development" and len(raw["items"]) == 3 and raw["seeded"] is False
    assert raw["samples"][0]["load"]["load1"] == 0.25 and "gpu" not in raw["samples"][0]
    assert raw["lock_owner"] == "bgtts bake-off" and raw["server_port"] == int(url.rsplit(":", 1)[1])
    assert all(i["seed"] is None for i in raw["items"])
    assert (tmp_path / "wavs" / "dev" / raw["items"][0]["wav"]).is_file()


@pytest.mark.skipif(not (shutil.which("afconvert") or shutil.which("ffmpeg")), reason="needs afconvert or ffmpeg")
def test_roundtrip_through_a_stub_voice_stt(http_stub, tmp_path):
    seen_fields = []

    def handle(method, path, body, h):
        assert path == "/v1/audio/transcriptions"
        seen_fields.append(body)
        reply(h, 200, json.dumps({"text": "Добро утро", "language": "bg"}).encode())

    url, _ = http_stub(handle)
    (tmp_path / "zonos").mkdir()
    wav = engines.wav_bytes(b"\x10\x00" * 44100, 44100)
    (tmp_path / "zonos" / "bm01.wav").write_bytes(wav)
    raw = {"candidate": "zonos", "run_id": "r1", "prereg_commit": "abc",
           "items": [{"id": "bm01", "wav": "zonos/bm01.wav", "sha256": hashlib.sha256(wav).hexdigest()},
                     {"id": "bm02", "wav": None, "sha256": None}]}
    rec = bench.roundtrip(raw, tmp_path, url, log=lambda *x: None)
    assert rec["requests"][0]["text"] == "Добро утро" and rec["requests"][1] == {
        "id": "bm02", "sha256": None, "text": "", "skipped": "no audio"}
    assert len(seen_fields) == 1
    body = seen_fields[0]
    assert b'name="model"\r\n\r\nSystran/faster-whisper-large-v3' in body and b'name="language"\r\n\r\nbg' in body
    assert bench.glossary_prompt().encode() in body
    # The audio sent is 16 kHz mono PCM16.
    i = body.index(b"RIFF")
    assert engines.parse_wav(body[i:body.rindex(b"\r\n--")])[1] == 16000


def test_roundtrip_refuses_a_wav_that_changed(tmp_path):
    (tmp_path / "zonos").mkdir()
    (tmp_path / "zonos" / "bm01.wav").write_bytes(b"changed")
    raw = {"candidate": "zonos", "run_id": "r1", "items": [{"id": "bm01", "wav": "zonos/bm01.wav", "sha256": "0"}]}
    with pytest.raises(SystemExit):
        bench.roundtrip(raw, tmp_path, "http://127.0.0.1:9", log=lambda *x: None)


def test_upload_files_layout(tmp_path):
    ld = tmp_path / "listening"
    (ld / "optional").mkdir(parents=True)
    for n in ("c01.wav", "rating-sheet.md", "rating-sheet.csv", "optional/o01.wav"):
        (ld / n).write_bytes(b"x")
    files = bench.upload_files("listening", ld, tmp_path / "key.json", [], tmp_path)
    assert sorted(r for _, r in files) == ["listening/c01.wav", "listening/optional/o01.wav",
                                           "listening/rating-sheet.csv", "listening/rating-sheet.md"]
    raws = [{"candidate": "piper", "items": [{"id": "bm01", "wav": "piper/bm01.wav"}, {"id": "bm02", "wav": None}]}]
    files = bench.upload_files("by-model", ld, tmp_path / "key.json", raws, tmp_path)
    assert [r for _, r in files] == ["by-model/piper/bm01.wav", "by-model/listening-key.json"]
    assert Path(files[0][0]) == tmp_path / "piper" / "bm01.wav"


def test_export_checks_the_frozen_files_at_the_runs_recorded_heads(tmp_path, monkeypatch):
    """cmd_export hands its runs to recorded_prereg_problems (tested above on a real repository),
    not to the work-tree check, and refuses on what it reports."""
    raw = {"candidate": "piper", "prereg_commit": "p" * 40, "head": "h" * 40}
    (tmp_path / "RAW-piper.json").write_text(json.dumps(raw))
    seen = []
    monkeypatch.setattr(bench, "record_problems", lambda raws, rts, pins_sha, prereg: [])
    monkeypatch.setattr(bench, "prereg_problems", lambda *a, **k: pytest.fail("the work-tree check was used"))
    monkeypatch.setattr(bench, "recorded_prereg_problems",
                        lambda raws, sha: seen.append((raws, sha)) or ["refused at the recorded head"])
    a = types.SimpleNamespace(raw=[str(tmp_path / "RAW-piper.json")], roundtrip=[], ratings=None, key=None,
                              uploads=None, out_dir=str(tmp_path / "out"), date="2026-12-03")
    assert bench.cmd_export(a) == bench.REFUSED_EXIT
    assert seen == [([raw], "p" * 40)]
    assert not (tmp_path / "out").exists()
