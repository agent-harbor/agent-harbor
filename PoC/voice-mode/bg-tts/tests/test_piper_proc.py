# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The GPL process boundary: Piper runs as its own process, never inside ours.

- Statically: no module of the service, and none of the conductor's, imports
  piper-tts (`piper`), and the container installs it in a separate venv.
- At run time, with the real piper-tts and the pinned voice when they are
  here (BG_TTS_PIPER_BIN or `piper` on PATH, BG_TTS_MODELS): the speech
  comes from a child process whose PID is not ours, and `piper` never
  appears in sys.modules.
- The pipe protocol (piper_proc.py), against fake_piper.py, a stand-in for
  the `piper` program. Why a stand-in: the real program cannot be made to
  crash or hang on cue, and these tests must also run where piper-tts is not
  installed. It speaks the same CLI protocol (--output-dir, "Wrote <path>").
Nothing is played: the program always gets --output-dir.
"""

import ast
import asyncio
import os
import sys
from pathlib import Path

import pytest

from conftest import real_piper
from piper_proc import PiperError, PiperProcess, one_line

HERE = Path(__file__).resolve().parent
SERVICE = HERE.parent
CONDUCTOR = SERVICE.parent / "conductor"


def imports(path: Path) -> set[str]:
    tree = ast.parse(path.read_text(), str(path))
    names = set()
    for node in ast.walk(tree):
        if isinstance(node, ast.Import):
            names |= {a.name.split(".")[0] for a in node.names}
        elif isinstance(node, ast.ImportFrom) and node.module and node.level == 0:
            names.add(node.module.split(".")[0])
    return names


def test_no_module_imports_piper(testlog):
    files = [p for p in [*SERVICE.glob("*.py"), *CONDUCTOR.glob("*.py")]]
    offenders = [str(p) for p in files if "piper" in imports(p)]
    testlog("checked", len(files), "files")
    assert files and not offenders
    dockerfile = (SERVICE / "Dockerfile").read_text()
    # piper-tts goes into its own venv, not the service's interpreter.
    assert "python -m venv /opt/piper" in dockerfile and "/opt/piper/bin/pip install" in dockerfile
    assert "PIPER_BIN=/opt/piper/bin/piper" in dockerfile


def test_negative_control_the_import_check_sees_a_piper_import(tmp_path):
    bad = tmp_path / "bad.py"
    bad.write_text("from piper import PiperVoice\n")
    assert "piper" in imports(bad)


def test_one_line_keeps_an_utterance_on_one_stdin_line():
    assert one_line("Здравей,\nкак си?\r\n") == "Здравей, как си?"
    assert one_line("!!! ...") == ""  # nothing speakable: never sent (the real CLI exits on it)
    assert one_line("  ") == ""


async def test_the_protocol_one_child_line_by_line(fake_piper, tmp_path, testlog):
    prog, log = fake_piper
    p = PiperProcess(prog, tmp_path / "voice.onnx", work_dir=tmp_path / "out", extra_args=["--log", str(log)])
    try:
        pcm, rate = await p.synthesize("Едно.")
        pcm2, _ = await p.synthesize("Две\nизречения.")
        empty = await p.synthesize("?!")
        testlog("pid", p.pid, "ours", os.getpid(), "lens", len(pcm), len(pcm2))
        assert rate == 22050 and len(pcm) == 2 * 100 * len("Едно.")
        assert len(pcm2) == 2 * 100 * len("Две изречения.")
        assert empty == (b"", 0)
        assert p.pid != os.getpid() and p.starts == 1  # one child, kept
        assert log.read_text().splitlines() == ["Едно.", "Две изречения."]  # "?!" never reached it
        assert list((tmp_path / "out").iterdir()) == []  # every WAV read and removed
    finally:
        await p.stop()


async def test_a_crashed_or_hung_child_fails_that_request_and_is_replaced(fake_piper, tmp_path, testlog):
    prog, log = fake_piper
    p = PiperProcess(prog, tmp_path / "voice.onnx", work_dir=tmp_path / "out", timeout=1.0,
                     extra_args=["--log", str(log)])
    try:
        await p.synthesize("Първо.")
        first = p.pid
        with pytest.raises(PiperError, match="exited"):
            await p.synthesize("CRASH")
        pcm, _ = await p.synthesize("Пак.")
        assert pcm and p.pid != first and p.starts == 2
        hung = p.pid
        with pytest.raises(PiperError, match="gave nothing"):
            await p.synthesize("HANG")
        pcm, _ = await p.synthesize("Отново.")
        testlog("pids", first, hung, p.pid)
        assert pcm and p.pid not in (first, hung) and p.starts == 3
    finally:
        await p.stop()


async def test_a_missing_program_is_an_error(tmp_path):
    p = PiperProcess(str(tmp_path / "no-such-piper"), tmp_path / "voice.onnx")
    with pytest.raises(PiperError, match="no piper program"):
        await p.synthesize("Здравей.")


@pytest.mark.skipif(real_piper() is None, reason="piper-tts or the pinned voice is not here (BG_TTS_MODELS)")
async def test_real_piper_speaks_from_its_own_process(tmp_path, testlog):
    from server import RATE, PiperEngine

    prog, models = real_piper()
    engine = PiperEngine(prog, models, work_dir=tmp_path / "out")
    try:
        await engine.load()
        pcm = await engine.synthesize("Здравей, това е тест.")
        child = engine.proc.pid
        testlog("child", child, "ours", os.getpid(), "bytes", len(pcm))
        assert child is not None and child != os.getpid()
        assert len(pcm) > 2 * RATE // 2  # more than half a second of 24 kHz speech
        assert "piper" not in sys.modules and not any(m.startswith("piper.") for m in sys.modules)
        # The child is the piper program itself.
        cmd = (await (await asyncio.create_subprocess_exec(
            "ps", "-o", "command=", "-p", str(child), stdout=asyncio.subprocess.PIPE)).communicate())[0].decode()
        assert "piper" in cmd and "--output-dir" in cmd
    finally:
        await engine.close()
