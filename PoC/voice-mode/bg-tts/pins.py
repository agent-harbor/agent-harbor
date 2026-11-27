# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""What the Bulgarian TTS service runs, pinned by revision and sha256, and how it is fetched.

Every file is fetched from its repository at a fixed revision and refused
unless its sha256 matches the one written here; `verify()` checks them again
before the service loads anything, so a file changed on disk is never loaded
or (for BgTTS's own Python modules) imported.

Provenance (checked 2026-11-27, README.md § Licences and provenance):

- Piper bg_BG-dimitar (medium), rhasspy/piper-voices: the voice is CC0
  (its MODEL_CARD: dataset OHF-Voice/voice-datasets, fine-tuned from the
  CC0 rdh voice); the repository is MIT. The engine, piper-tts, is
  GPL-3.0-or-later and runs only as its own process (piper_proc.py).
- BgTTS-38M-V2: the authoritative repository is beleata74/BgTTS-38M-V2, by
  its author (the card's citation and every sample URL name it).
  didodo11/BgTTS-38M-V2, pinned by the Bulgarian test, is a Hugging Face
  "Duplicate from beleata74/BgTTS-38M-V2" (its only commit, 2026-10-18) of
  revision 3f6ca06b3ca7, byte-identical in every file (same git and LFS
  object ids), so the pin moves to the original. Licence: Apache-2.0, as the
  card's metadata and its License section state; the repository has no
  LICENSE file and the card does not document its 1,537 hours of training data.
- MioCodec-25Hz-24kHz (the codec BgTTS decodes with), Aratako: MIT (card;
  the miocodec package's LICENSE). Its card lists its training sets,
  including amphion/Emilia-Dataset, whose original Emilia part is
  CC BY-NC-4.0 (Emilia-YODAS is CC BY 4.0); which part was used is not stated.
- WavLM base+ (MioCodec's SSL encoder, needed to compute a speaker
  embedding), torchaudio's WAVLM_BASE_PLUS from download.pytorch.org:
  MIT (microsoft/unilm), redistributed by torchaudio under the same licence.
"""

from __future__ import annotations

import hashlib
import os
import urllib.request
from pathlib import Path

HF = "https://huggingface.co"

# name -> {"dir": local subdirectory, "files": [(url, local name, sha256)]}
PINS: dict[str, dict] = {
    "piper-bg": {
        "dir": "piper-bg",
        "what": "Piper bg_BG-dimitar (medium), rhasspy/piper-voices",
        "revision": "5ec43b186ef915a195d3ddbcfd9916e76c503c3f",
        "files": [
            (f"{HF}/rhasspy/piper-voices/resolve/5ec43b186ef915a195d3ddbcfd9916e76c503c3f/bg/bg_BG/dimitar/medium/"
             "bg_BG-dimitar-medium.onnx", "bg_BG-dimitar-medium.onnx",
             "2305bc55def71c799fbfc866d15415f57a3465097b7bf9be41a14a26574ad6f3"),
            (f"{HF}/rhasspy/piper-voices/resolve/5ec43b186ef915a195d3ddbcfd9916e76c503c3f/bg/bg_BG/dimitar/medium/"
             "bg_BG-dimitar-medium.onnx.json", "bg_BG-dimitar-medium.onnx.json",
             "5e604812cfc68864643ae2b76bdfaea24142afb21f1830f099f2362a3280d514"),
            (f"{HF}/rhasspy/piper-voices/resolve/5ec43b186ef915a195d3ddbcfd9916e76c503c3f/bg/bg_BG/dimitar/medium/"
             "MODEL_CARD", "MODEL_CARD", "88fd2a9181a24bb4dbd21b76e2f8aad9eafb43fd1d78cd1ef4a5bbd0ac2eb6f8"),
        ],
    },
    "bgtts": {
        "dir": "bgtts",
        "what": "BgTTS-38M-V2, beleata74/BgTTS-38M-V2",
        "revision": "3f6ca06b3ca78352eb00d8e96349c0bedaa3d2f1",
        "files": [
            (f"{HF}/beleata74/BgTTS-38M-V2/resolve/3f6ca06b3ca78352eb00d8e96349c0bedaa3d2f1/{name}", name, sha)
            for name, sha in (
                ("checkpoint_inference.pt", "b072815b1b915f2df60dc38d83bd9d524e9f67b76b64b91c36521dd59045a8ef"),
                ("model.py", "4debd0c28918eacbd1b1314e89bc73c347750d5b828afc9d9a9bd02d44737eee"),
                ("tokenizer.py", "e105c9a2a3b841c97e2d5db73252fe3cd0b8d9f1cdb0a3654cc928f7b6620014"),
                ("config.py", "8ea640b884189857c75a571024f82629c36d3df69beb798e0dbaa74a199be279"),
                ("inference.py", "bba993f5e2f1fe1b8c5c002653f727a4c14eb7038b198c41d4ff84afc0c1b7d9"),
                ("codec.py", "30adc62593532410ea239e210d032c33b55613607c52f9446cc0fb3fa278e92d"),
                ("README.md", "f63b06dc1dd3842b14c3bb61d24c6e9abb2f27885b3ab43a2acbd0ae142efc59"),
            )
        ],
    },
    "miocodec": {
        "dir": "miocodec",
        "what": "MioCodec-25Hz-24kHz, Aratako/MioCodec-25Hz-24kHz",
        "revision": "3a737f0de2c6324cb2fe40c1fbd1056c7add423d",
        "files": [
            (f"{HF}/Aratako/MioCodec-25Hz-24kHz/resolve/3a737f0de2c6324cb2fe40c1fbd1056c7add423d/{name}", name, sha)
            for name, sha in (
                ("config.yaml", "24a8567efe57b0b6f7a10930a1850738c54d98455d307496a368ca853ffb38c8"),
                ("model.safetensors", "60483759cde136451d53ff5a2f7e283c015758ab540de9037b5d4519366a7705"),
                ("README.md", "98f35d3936f81d32be9e7a27aa1f72b3d0294718e1dda1fa0ba63235ef315742"),
            )
        ],
    },
    "wavlm": {
        # torch.hub's cache layout, so torchaudio finds it and never downloads it itself.
        "dir": "torch-hub/checkpoints",
        "what": "WavLM base+ (torchaudio WAVLM_BASE_PLUS)",
        "revision": "torchaudio 2.9.1",
        "files": [("https://download.pytorch.org/torchaudio/models/wavlm_base_plus.pth", "wavlm_base_plus.pth",
                   "136a3e720c04f2c77bf7a4dc6a3868b14d5a2c145a988114b733cb1a8428be98")],
    },
}
# What each service model needs.
NEEDS = {"piper-bg": ("piper-bg",), "bgtts": ("bgtts", "miocodec", "wavlm", "piper-bg")}
# bgtts needs piper-bg too: its speaker reference is Piper dimitar's own voice (server.py).


def sha256_of(path: Path) -> str:
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def path_of(root: Path, pin: str, name: str) -> Path:
    return Path(root) / PINS[pin]["dir"] / name


def verify(root: str | os.PathLike, pins=None) -> list[str]:
    """Why the files on disk are not the pinned ones (empty when they are)."""
    problems = []
    for pin in pins or PINS:
        for _url, name, want in PINS[pin]["files"]:
            p = path_of(Path(root), pin, name)
            if not p.is_file():
                problems.append(f"{p}: missing (fetch it: python pins.py fetch --root {root})")
            elif (got := sha256_of(p)) != want:
                problems.append(f"{p}: sha256 {got}, pinned {want}")
    return problems


def fetch(root: str | os.PathLike, pins=None, min_free_gib: float = 3.0) -> None:
    """Download every pinned file not already on disk with the right hash; refuse a mismatch."""
    root = Path(root)
    for pin in pins or PINS:
        for url, name, want in PINS[pin]["files"]:
            p = path_of(root, pin, name)
            if p.is_file() and sha256_of(p) == want:
                continue
            p.parent.mkdir(parents=True, exist_ok=True)
            st = os.statvfs(p.parent)
            if st.f_bavail * st.f_frsize / 2**30 < min_free_gib:
                raise SystemExit(f"stopped: under {min_free_gib} GiB free at {p.parent}")
            part = p.with_name(p.name + ".part")
            urllib.request.urlretrieve(url, part)
            got = sha256_of(part)
            if got != want:
                part.unlink()
                raise SystemExit(f"{url}: sha256 {got}, pinned {want}; removed")
            part.replace(p)


def main(argv=None) -> int:
    import argparse

    ap = argparse.ArgumentParser(description="Fetch or verify the pinned model files.")
    ap.add_argument("cmd", choices=["fetch", "verify"])
    ap.add_argument("--root", required=True, help="the models directory")
    ap.add_argument("--model", choices=list(NEEDS), action="append", help="only what this model needs")
    a = ap.parse_args(argv)
    pins = sorted({p for m in a.model for p in NEEDS[m]}) if a.model else None
    if a.cmd == "fetch":
        fetch(a.root, pins)
    problems = verify(a.root, pins)
    for p in problems:
        print(p)
    return 1 if problems else 0


if __name__ == "__main__":
    raise SystemExit(main())
