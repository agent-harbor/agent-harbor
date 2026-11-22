#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Frozen, hashed `say -o` corpora: generate the WAVs, write the manifest that
pre-registers them, and check a corpus on disk against its manifest.

Shared by the VUC-T1 transcription corpus (vuc_t1_corpus.py) and the VUC-R3
answer corpus (../readback/r3_corpus.py), so both freeze their audio the same
way. An item is a dict with at least `id`, `voice` and `spoken` (what `say`
reads); everything else (the reference, the context, the expected parse) is
the corpus's own and is copied into the manifest verbatim.

The audio is made exactly as stt_prompt_bench.wav_for makes it: macOS
`say -v <voice> -o <id>-<voice>.wav --data-format=LEI16@16000 <spoken>`, a
16 kHz mono 16-bit PCM WAV. Nothing is played aloud. `say` is deterministic
for a given macOS build and voice (two runs give byte-identical files), so
the manifest records the macOS version beside each WAV's sha256: on another
build a regenerated WAV may differ, and `verify` then says so rather than
silently accepting new audio.

A manifest is written once (`write_manifest` refuses to overwrite one) and
committed before any run: it is the pre-registration. `verify` is what a
bench's --dry-run and its run both call before touching a WAV.

Standard library only.
"""

from __future__ import annotations

import hashlib
import json
import platform
import subprocess
import wave
from pathlib import Path

SAY_FORMAT = "LEI16@16000"  # stt_prompt_bench.wav_for's format


def wav_name(item: dict) -> str:
    """The file name stt_prompt_bench.wav_for uses: <id>-<voice>.wav."""
    return f"{item['id']}-{item['voice']}.wav"


def say_wav(path: Path, voice: str, text: str) -> None:
    """`say -o` one utterance to a 16 kHz PCM16 WAV (never to the speakers)."""
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp = path.with_suffix(".tmp.wav")
    subprocess.run(["say", "-v", voice, "-o", str(tmp), f"--data-format={SAY_FORMAT}", text], check=True)
    tmp.replace(path)


def sha256_of(path: Path) -> str:
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(1 << 16), b""):
            h.update(chunk)
    return h.hexdigest()


def audio_secs(path: Path) -> float:
    with wave.open(str(path)) as w:
        if w.getframerate() != 16000 or w.getsampwidth() != 2 or w.getnchannels() != 1:
            raise ValueError(f"{path}: not 16 kHz mono PCM16")
        return round(w.getnframes() / w.getframerate(), 3)


def macos_version() -> str:
    """The macOS product version and build `say` ran on ("26.5.1 (25F80)")."""
    try:
        ver = subprocess.run(["sw_vers", "-productVersion"], capture_output=True, text=True, check=True).stdout.strip()
        build = subprocess.run(["sw_vers", "-buildVersion"], capture_output=True, text=True, check=True).stdout.strip()
        return f"{ver} ({build})"
    except (OSError, subprocess.CalledProcessError):
        return platform.platform()


def corpus_sha256(items: list[dict]) -> str:
    """One hash over every item (its text, its expectations and its WAV's
    hash), in manifest order: a changed word or a changed file changes it."""
    return hashlib.sha256(json.dumps(items, sort_keys=True, ensure_ascii=False).encode()).hexdigest()


def generate(items: list[dict], wav_dir: Path, regenerate: bool = False) -> list[dict]:
    """Make every item's WAV (unless it exists and not `regenerate`) and return
    the manifest entries: the item, its file, sha256, size and duration."""
    out = []
    for it in items:
        p = wav_dir / wav_name(it)
        if regenerate or not p.exists():
            say_wav(p, it["voice"], it["spoken"])
        out.append({**it, "wav": p.name, "sha256": sha256_of(p), "bytes": p.stat().st_size,
                    "audio_secs": audio_secs(p)})
    return out


def build_manifest(schema: str, items: list[dict], wav_dir: Path, wav_dir_note: str, extra: dict | None = None) -> dict:
    entries = generate(items, wav_dir)
    return {"schema": schema, "macos": macos_version(), "say_format": SAY_FORMAT,
            "wav_dir": str(wav_dir), "wav_dir_note": wav_dir_note, **(extra or {}),
            "count": len(entries), "corpus_sha256": corpus_sha256(entries), "items": entries}


def write_manifest(manifest: dict, path: Path, force: bool = False) -> None:
    """Write the manifest once: an existing one is the pre-registration and is
    not replaced (force only for a corpus that was never committed)."""
    if path.exists() and not force:
        raise FileExistsError(f"{path} exists: the corpus is frozen; it is not rewritten")
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(manifest, indent=1, ensure_ascii=False) + "\n")


def load_manifest(path: Path) -> dict:
    return json.loads(Path(path).read_text())


def text_problems(manifest: dict, items: list[dict], schema: str) -> list[str]:
    """Why the corpus defined in code is not the manifest's: every item's
    fields must equal its manifest entry's (minus the file fields), in order."""
    problems = []
    if manifest.get("schema") != schema:
        problems.append(f"manifest schema {manifest.get('schema')!r}, expected {schema!r}")
    entries = manifest.get("items") or []
    if [e.get("id") for e in entries] != [i["id"] for i in items]:
        problems.append("the manifest's item ids (or their order) are not the corpus's")
    by = {e.get("id"): e for e in entries}
    for it in items:
        e = by.get(it["id"])
        if e is None:
            continue
        for k, v in it.items():
            if e.get(k) != v:
                problems.append(f"{it['id']}: {k} is {v!r} in the code but {e.get(k)!r} in the manifest")
    if entries and manifest.get("corpus_sha256") != corpus_sha256(entries):
        problems.append("corpus_sha256 does not match the manifest's items (the manifest was edited)")
    if manifest.get("count") != len(entries):
        problems.append(f"count {manifest.get('count')} but {len(entries)} items")
    return problems


def wav_problems(manifest: dict, wav_dir: Path) -> list[str]:
    """Why the WAVs on disk are not the manifest's: each must exist with its
    recorded sha256."""
    problems = []
    for e in manifest.get("items") or []:
        p = Path(wav_dir) / e.get("wav", "")
        if not p.is_file():
            problems.append(f"{e.get('id')}: {p} is missing")
        elif sha256_of(p) != e.get("sha256"):
            problems.append(f"{e.get('id')}: {p} sha256 differs from the manifest")
    return problems
