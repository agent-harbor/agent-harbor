# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The parts of the server containers that run without a model: the pin check before start,
the offline Hugging Face snapshot, and the HTTP layer of the bake-off's own wrappers, driven
by the bench's real client.

Why a stand-in synthesizer: the model (OmniVoice, Supertonic) needs its weights and, for
omni-bg, a GPU. The function passed to the HTTP layer returns a fixed WAV, so the request
parsing, error handling and the client's decoding run for real; the reference script's
command runner records argv instead of running `say`, because the test checks that every
`say` call writes to a file (-o) and never reaches the speakers."""

import hashlib
import json
import sys
import threading
from pathlib import Path

import pytest

import engines
import pins
import reference

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "servers"))
import serving  # noqa: E402

P = pins.load()


@pytest.fixture
def wrapper():
    started = []

    def start(synth):
        srv = serving.make_server(synth, {"status": "healthy"}, 0, "127.0.0.1")
        threading.Thread(target=srv.serve_forever, daemon=True).start()
        started.append(srv)
        return f"http://127.0.0.1:{srv.server_address[1]}"

    yield start
    for s in started:
        s.shutdown()
        s.server_close()


def test_wrapper_http_layer_with_the_bench_client(wrapper):
    got = []

    def synth(text, seed):
        got.append((text, seed))
        return engines.wav_bytes(b"\x07\x00" * 2400, 24000)

    url = wrapper(synth)
    a = engines.make("omni-bg", url, P)
    r = a.synth("Тест.", 20261130)
    assert got == [("Тест.", 20261130)] and r["rate"] == 24000 and len(r["pcm"]) == 4800
    assert a.health() == {"status": 200, "body": {"status": "healthy"}}


def test_wrapper_reports_a_failed_synthesis_and_a_bad_request(wrapper):
    def synth(text, seed):
        raise RuntimeError("CUDA out of memory")

    url = wrapper(synth)
    with pytest.raises(engines.SynthError, match="500.*out of memory"):
        engines.make("supertonic", url, P).synth("x", 1)
    r = engines.request(url, "POST", "/synthesize", {"text": "", "seed": 1})
    assert r.status == 400


def test_verify_or_exit_refuses_unpinned_weights(tmp_path):
    with pytest.raises(SystemExit, match="refusing to start"):
        serving.verify_or_exit("supertonic", tmp_path)


def test_hf_snapshot_points_main_at_the_pinned_revision(tmp_path):
    root, hf = tmp_path / "models", tmp_path / "hf"
    made = serving.hf_snapshot("zonos", root, hf)
    z = P["candidates"]["zonos"]
    repo = hf / "hub" / "models--Zyphra--ZONOS3-Mini"
    assert (repo / "refs" / "main").read_text() == z["revision"]
    link = repo / "snapshots" / z["revision"] / "lm/zonos3_mini/model.pth"
    assert str(link) in made and link.is_symlink() and link.readlink() == root / "zonos/lm/zonos3_mini/model.pth"


def test_offline_env_forbids_downloads_and_unpickling(tmp_path):
    env = serving.offline_env(tmp_path)
    assert env["HF_HUB_OFFLINE"] == "1" and env["TORCH_FORCE_WEIGHTS_ONLY_LOAD"] == "1"


def test_reference_is_written_to_a_file_never_spoken(tmp_path):
    calls = []

    def run(cmd, check):
        calls.append(cmd)
        if cmd[0] == "afconvert":
            Path(cmd[-1]).write_bytes(engines.wav_bytes(b"\x00\x00" * 10, 24000))

    r = reference.make(tmp_path, run=run)
    assert calls[0][:4] == ["say", "-v", "Daria", "-o"]
    assert calls[1][:7] == ["afconvert", "-f", "WAVE", "-d", "LEI16@24000", "-c", "1"]
    assert r["transcript"] == "Добър ден. Това е кратък пример на моя глас за настройка на модела."
    assert (tmp_path / reference.TEXT_NAME).read_text().strip() == r["transcript"]
    assert r["sha256"] == hashlib.sha256((tmp_path / reference.WAV_NAME).read_bytes()).hexdigest()


def test_bgtts_container_and_its_context_allowlist():
    d = Path(__file__).resolve().parents[1] / "servers" / "bgtts"
    df = (d / "Dockerfile").read_text()
    allow = [x[1:] for x in (d / "Dockerfile.dockerignore").read_text().splitlines() if x.startswith("!")]
    copied = set()
    for line in df.splitlines():
        if line.startswith("COPY "):
            copied.update(line.split()[1:-1])
    assert copied == set(allow)  # the context sends exactly what the image copies
    assert "bulgarian/tts.py" in copied and "--gpus" not in df
    for rel in allow:  # every file exists where the build context (PoC/voice-mode) expects it
        assert (d.parents[2] / rel).is_file(), rel


def test_bgtts_reference_is_placed_once_and_never_replaced(tmp_path):
    import importlib.util

    spec = importlib.util.spec_from_file_location("bgtts_server", Path(__file__).resolve().parents[1]
                                                  / "servers" / "bgtts" / "server.py")
    srv = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(srv)
    ref = tmp_path / "daria.wav"
    ref.write_bytes(b"RIFF reference")
    sha = srv.place_reference(tmp_path, ref)
    assert (tmp_path / srv.REF_NAME).read_bytes() == ref.read_bytes() and len(sha) == 64
    assert srv.place_reference(tmp_path, ref) == sha
    (tmp_path / "other.wav").write_bytes(b"other")
    with pytest.raises(SystemExit, match="refusing"):
        srv.place_reference(tmp_path, tmp_path / "other.wav")
    assert srv.BULGARIAN.joinpath("tts.py").is_file()


@pytest.mark.parametrize("cid", ["zonos", "omni-bg", "higgs", "supertonic"])
def test_each_container_copies_what_its_server_imports(cid):
    d = Path(__file__).resolve().parents[1] / "servers" / cid
    df = (d / "Dockerfile").read_text()
    for need in ("COPY pins.py pins.json /bakeoff/", "servers/serving.py", f"servers/{cid}/server.py",
                 f"servers/{cid}/requirements.txt"):
        assert need in df, need
    assert "--gpus" in df or cid == "supertonic"
    assert json.loads(json.dumps(P["candidates"][cid]["server"]))  # documented in pins.json
