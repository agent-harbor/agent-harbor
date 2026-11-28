# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Loading PyTorch checkpoints without running code from them.

A `.pt` file is a zip whose `data.pkl` is a Python pickle, and unpickling
calls whatever callables the pickle names (its GLOBAL / STACK_GLOBAL opcodes,
https://docs.python.org/3/library/pickle.html#restricting-globals), so an
untrusted checkpoint can run arbitrary code when it is loaded. BgTTS-38M-V2's
own loader (`model.load_for_inference`) calls `torch.load(...,
weights_only=False)`, which permits exactly that, and torchaudio's WavLM
download (`torch.hub.load_state_dict_from_url`, whose `weights_only`
defaults to False) does the same for the codec's encoder. This service never
calls either loader that way. Three layers, any one of which refuses a
checkpoint that carries code:

1. `scan_globals` reads the pickle with `pickletools` (it parses, it never
   executes) and lists every global it would import. `check_globals` refuses
   any global outside ALLOWED_GLOBALS: the tensor-rebuild helpers, storage
   types and containers a state dict needs, nothing that can run a command.
2. `load_checkpoint` then calls `torch.load(weights_only=True)`, PyTorch's own
   restricted unpickler
   (https://pytorch.org/docs/stable/notes/serialization.html#weights-only).
3. `force_weights_only()` sets TORCH_FORCE_WEIGHTS_ONLY_LOAD=1 for the whole
   process before torch is imported, so even a library's `torch.load(...,
   weights_only=False)` loads weights only (torch/serialization.py reads the
   variable on every load, torch >= 2.6), and refuses to start if
   TORCH_FORCE_NO_WEIGHTS_ONLY_LOAD is set.

Safetensors files (MioCodec's weights) carry no code and need none of this.
"""

from __future__ import annotations

import io
import os
import pickletools
import zipfile
from pathlib import Path

# What a plain state dict (tensors in dicts and lists, numbers, strings) needs.
ALLOWED_GLOBALS = frozenset({
    "collections OrderedDict",
    "torch._utils _rebuild_tensor_v2",
    "torch._utils _rebuild_tensor",
    "torch._utils _rebuild_parameter",
    "torch._utils _rebuild_parameter_with_state",
    "torch FloatStorage", "torch HalfStorage", "torch BFloat16Storage", "torch DoubleStorage",
    "torch LongStorage", "torch IntStorage", "torch ShortStorage", "torch CharStorage",
    "torch ByteStorage", "torch BoolStorage",
    "torch float32", "torch float16", "torch bfloat16", "torch float64", "torch int64", "torch int32",
    "torch.serialization _get_layout", "torch strided",
    "builtins set", "builtins frozenset", "builtins slice",
})


class UnsafeCheckpoint(ValueError):
    """A checkpoint names a global outside ALLOWED_GLOBALS (it could run code when loaded)."""


def _pickles(path: Path) -> list[tuple[str, bytes]]:
    """The pickle streams of a checkpoint: every *.pkl of a zip checkpoint, or the file itself."""
    if zipfile.is_zipfile(path):
        with zipfile.ZipFile(path) as z:
            return [(n, z.read(n)) for n in z.namelist() if n.endswith(".pkl")]
    return [(path.name, path.read_bytes())]


def scan_globals(path: str | os.PathLike) -> set[str]:
    """Every "module name" global the checkpoint's pickles would import, read without executing them.

    GLOBAL carries "module name" inline; STACK_GLOBAL takes the two most recent
    string pushes (SHORT_BINUNICODE / BINUNICODE / UNICODE, possibly memoized
    and fetched back with BINGET / LONG_BINGET, which this tracks)."""
    found: set[str] = set()
    for name, data in _pickles(Path(path)):
        strings: list[str] = []
        memo: dict[int, object] = {}
        last = None
        try:
            for op, arg, _pos in pickletools.genops(io.BytesIO(data)):
                if op.name == "GLOBAL":
                    found.add(arg.replace("\n", " ").strip())
                    last = None
                elif op.name in ("SHORT_BINUNICODE", "BINUNICODE", "UNICODE", "BINUNICODE8"):
                    strings.append(arg)
                    last = arg
                elif op.name == "MEMOIZE":
                    memo[len(memo)] = last
                elif op.name in ("BINPUT", "LONG_BINPUT", "PUT"):
                    memo[int(arg)] = last
                elif op.name in ("BINGET", "LONG_BINGET", "GET"):
                    got = memo.get(int(arg))
                    if isinstance(got, str):
                        strings.append(got)
                    last = got
                elif op.name == "STACK_GLOBAL":
                    if len(strings) < 2:
                        found.add(f"<unresolved STACK_GLOBAL in {name}>")
                    else:
                        found.add(f"{strings[-2]} {strings[-1]}")
                    last = None
                else:
                    last = None
        except Exception as e:  # noqa: BLE001 - a pickle we cannot parse is not loaded
            found.add(f"<unparseable pickle {name}: {type(e).__name__}>")
    return found


def check_globals(path: str | os.PathLike, allowed: frozenset[str] = ALLOWED_GLOBALS) -> None:
    """Raise UnsafeCheckpoint when the checkpoint names any global outside `allowed`."""
    bad = sorted(g for g in scan_globals(path) if g not in allowed)
    if bad:
        raise UnsafeCheckpoint(f"{path}: refusing to load, it names globals outside the allow-list: {bad}")


def force_weights_only() -> None:
    """Make every torch.load in this process weights-only (call before importing torch)."""
    if os.environ.get("TORCH_FORCE_NO_WEIGHTS_ONLY_LOAD", "0").lower() in ("1", "y", "yes", "true"):
        raise RuntimeError("TORCH_FORCE_NO_WEIGHTS_ONLY_LOAD is set: this service loads weights only")
    os.environ["TORCH_FORCE_WEIGHTS_ONLY_LOAD"] = "1"


def load_checkpoint(path: str | os.PathLike, map_location="cpu"):
    """The checkpoint's contents, after check_globals, through torch.load(weights_only=True)."""
    check_globals(path)
    import torch  # noqa: PLC0415 - torch is heavy; only the BgTTS model needs it

    return torch.load(path, map_location=map_location, weights_only=True)
