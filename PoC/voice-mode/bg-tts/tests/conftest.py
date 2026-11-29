# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The Bulgarian TTS service's tests, with the per-test log file
(../../latency/tests/testlog.py). Nothing is played; no GPU server is used."""

import os
import shutil
import sys
from pathlib import Path

import pytest

HERE = Path(__file__).resolve().parent
for p in (HERE.parent, HERE.parent.parent / "latency" / "tests"):
    sys.path.insert(0, str(p))

from testlog import testlog  # noqa: E402,F401 - autouse: every test writes its own log file


@pytest.fixture
def fake_piper(tmp_path):
    """A `piper` program (a shell wrapper around fake_piper.py) and the log of the lines it got."""
    log = tmp_path / "lines.log"
    wrapper = tmp_path / "piper"
    wrapper.write_text(f'#!/bin/sh\nexec "{sys.executable}" "{HERE / "fake_piper.py"}" "$@"\n')
    wrapper.chmod(0o755)
    return str(wrapper), log


def real_piper():
    """(piper program, models root) when piper-tts and the pinned voice are here, else None:
    BG_TTS_PIPER_BIN (or `piper` on PATH) and BG_TTS_MODELS (pins.py fetch --root)."""
    import pins

    piper = os.environ.get("BG_TTS_PIPER_BIN") or shutil.which("piper")
    models = os.environ.get("BG_TTS_MODELS")
    if not piper or not models or pins.verify(models, ("piper-bg",)):
        return None
    return piper, Path(models)
