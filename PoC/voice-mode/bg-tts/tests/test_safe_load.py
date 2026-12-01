# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Loading checkpoints safely (safe_load.py), with negative controls: a
pickle that carries code is refused by every layer, and the code never runs.

The malicious pickle's payload creates a marker directory, so a test can tell
whether it ran: harmless, but it would show an unsafe load. No double is
used; the torch layers are skipped where torch is not installed.
"""

import os
import pickle
import subprocess
import sys
from pathlib import Path

import pytest

import pins
import safe_load

HERE = Path(__file__).resolve().parent


class Payload:
    """Unpickling this calls os.mkdir(marker): code run by a load."""

    def __init__(self, marker):
        self.marker = str(marker)

    def __reduce__(self):
        return (os.mkdir, (self.marker,))


def test_plain_pickle_with_code_is_refused_unrun(tmp_path, testlog):
    marker = tmp_path / "ran"
    bad = tmp_path / "bad.pkl"
    bad.write_bytes(pickle.dumps({"model_state_dict": {}, "x": Payload(marker)}, protocol=4))
    found = safe_load.scan_globals(bad)
    testlog("globals", sorted(found))
    assert any("mkdir" in g for g in found)
    with pytest.raises(safe_load.UnsafeCheckpoint, match="allow-list"):
        safe_load.check_globals(bad)
    assert not marker.exists()


@pytest.mark.parametrize("protocol", [0, 2, 4, 5])
def test_every_pickle_protocol_is_scanned(tmp_path, protocol):
    bad = tmp_path / f"bad{protocol}.pkl"
    bad.write_bytes(pickle.dumps(Payload(tmp_path / "ran"), protocol=protocol))
    with pytest.raises(safe_load.UnsafeCheckpoint):
        safe_load.check_globals(bad)
    assert not (tmp_path / "ran").exists()


torch = pytest.importorskip("torch")


def test_torch_checkpoint_with_code_is_refused_by_both_layers(tmp_path, testlog):
    marker = tmp_path / "ran"
    bad = tmp_path / "bad.pt"
    torch.save({"model_state_dict": {"w": torch.zeros(2)}, "x": Payload(marker)}, bad)
    with pytest.raises(safe_load.UnsafeCheckpoint):
        safe_load.load_checkpoint(bad)  # layer 1: the scan
    with pytest.raises(pickle.UnpicklingError):
        torch.load(bad, weights_only=True)  # layer 2, on its own: torch's restricted unpickler
    testlog("marker exists", marker.exists())
    assert not marker.exists()


def test_forced_weights_only_overrides_a_librarys_unsafe_call(tmp_path):
    # Layer 3, in a fresh interpreter: with force_weights_only() set before torch is
    # imported, even torch.load(..., weights_only=False) (BgTTS's own loader; torch.hub's
    # default) refuses the payload.
    marker = tmp_path / "ran"
    bad = tmp_path / "bad.pt"
    torch.save({"x": Payload(marker)}, bad)
    code = (f"import sys; sys.path[:0] = [{str(HERE.parent)!r}, {str(HERE)!r}]\n"
            "import safe_load; safe_load.force_weights_only()\n"
            "import pickle, torch\n"
            f"try:\n    torch.load({str(bad)!r}, weights_only=False)\nexcept pickle.UnpicklingError:\n"
            "    print('refused')\n")
    env = {k: v for k, v in os.environ.items() if not k.startswith("TORCH_FORCE")}
    out = subprocess.run([sys.executable, "-c", code], capture_output=True, text=True, env=env, timeout=120)
    assert out.stdout.strip() == "refused", out.stderr[-2000:]
    assert not marker.exists()
    # Negative control: without the forcing, the same call runs the payload.
    plain = code.replace("safe_load.force_weights_only()", "pass")
    subprocess.run([sys.executable, "-c", plain], capture_output=True, text=True, env=env, timeout=120)
    assert marker.exists()


def test_the_opposite_override_is_refused(monkeypatch):
    monkeypatch.setenv("TORCH_FORCE_NO_WEIGHTS_ONLY_LOAD", "1")
    with pytest.raises(RuntimeError, match="weights only"):
        safe_load.force_weights_only()


def test_a_plain_state_dict_loads(tmp_path):
    good = tmp_path / "good.pt"
    torch.save({"config": {"d": 4}, "model_state_dict": {"w": torch.ones(3)}}, good)
    assert sorted(safe_load.scan_globals(good)) == sorted(
        g for g in safe_load.scan_globals(good) if g in safe_load.ALLOWED_GLOBALS)
    got = safe_load.load_checkpoint(good)
    assert got["config"] == {"d": 4} and torch.equal(got["model_state_dict"]["w"], torch.ones(3))


@pytest.mark.skipif(not os.environ.get("BG_TTS_MODELS"), reason="BG_TTS_MODELS (the pinned files) is not set")
def test_the_pinned_checkpoints_are_plain_state_dicts():
    root = Path(os.environ["BG_TTS_MODELS"])
    for pin, name in (("bgtts", "checkpoint_inference.pt"), ("wavlm", "wavlm_base_plus.pth")):
        safe_load.check_globals(pins.path_of(root, pin, name))
