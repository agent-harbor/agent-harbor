#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The study's validity rule, checked inside the exact study image before
the talker is stopped (prereg.json "image"; README.md, "Running it"):

    docker run --rm --entrypoint python -v $HOME/voice-poc/hf:/hf:ro \\
      -e INTEG_IMAGE_LAYERS="$(docker image inspect -f '{{json .RootFS.Layers}}' vuc-integ:2026-11-27)" \\
      -e INTEG_BASE_ID="$(docker image inspect -f '{{.Id}}' voice-talker:latest)" \\
      -e INTEG_BASE_LAYERS="$(docker image inspect -f '{{json .RootFS.Layers}}' voice-talker:latest)" \\
      vuc-integ:2026-11-27 /integ/prerun_check.py

It needs no GPU and starts nothing. It prints one JSON object (every hash it
computed, and the problems) and exits 1 unless every check holds:
- the pre-registration is approved: its top-level `status`, `bars.status`
  and `listening.status` each start with "approved " (an unapproved,
  proposed pre-registration must never run);
- the talker sources in /app (minicpm.py, server.py, onset.py) and the
  study's own files in /integ have the registered sha256;
- the base image's id is the registered one, and the study image is that
  base plus exactly the registered number of layers (its RootFS layer
  digests start with the base's: `docker image inspect` on the host,
  passed in, because a container cannot see its own image);
- a C compiler is on PATH (TorchInductor compiles with it; the spike's
  first run had none and silently ran eager);
- torch and transformers are the registered versions;
- the model's remote code in the mounted Hugging Face cache, at the
  registered revision, has the registered sha256.
Standard library only.
"""

# cspell:ignore prereg

from __future__ import annotations

import hashlib
import importlib.metadata
import json
import os
import shutil
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent


def sha256_file(path: Path) -> str | None:
    try:
        return hashlib.sha256(path.read_bytes()).hexdigest()
    except OSError:
        return None


def approval_problems(prereg: dict) -> list[str]:
    """The statuses that do not read approved ("approved <date> by <name> ...")."""
    out = []
    for where, status in (("status", prereg.get("status")), ("bars.status", (prereg.get("bars") or {}).get("status")),
                          ("listening.status", (prereg.get("listening") or {}).get("status"))):
        if not isinstance(status, str) or not status.startswith("approved "):
            out.append(f"prereg.json {where} is {str(status)[:60]!r}, not approved")
    return out


def check(prereg: dict, prereg_sha: str, env: dict, app: Path, study: Path, hf: Path) -> dict:
    """Every check above; returns {"ok", "problems", "observed"}."""
    reg = prereg["image"]
    problems: list[str] = approval_problems(prereg)
    observed: dict = {"prereg_sha256": prereg_sha, "talker_sources": {}, "study_sources": {},
                      "statuses": [prereg.get("status"), (prereg.get("bars") or {}).get("status"),
                                   (prereg.get("listening") or {}).get("status")]}
    for name, want in reg["talker_sources"].items():
        got = observed["talker_sources"][name] = sha256_file(app / name)
        if got != want:
            problems.append(f"{app / name}: sha256 {str(got)[:12]}, registered {want[:12]}")
    for name, want in reg["study_sources"].items():
        got = observed["study_sources"][name] = sha256_file(study / name)
        if got != want:
            problems.append(f"{study / name}: sha256 {str(got)[:12]}, registered {want[:12]}")
    base_id = env.get("INTEG_BASE_ID", "").strip()
    observed["base_id"] = base_id
    if base_id != reg["base_id"]:
        problems.append(f"base image id {base_id[:19] or '(not given)'}, registered {reg['base_id'][:19]}")
    try:
        layers = json.loads(env.get("INTEG_IMAGE_LAYERS") or "null")
        base_layers = json.loads(env.get("INTEG_BASE_LAYERS") or "null")
    except ValueError as e:
        layers = base_layers = None
        problems.append(f"the layer lists are not JSON: {e}")
    observed["layers"], observed["base_layers"] = layers, base_layers
    if not isinstance(layers, list) or not isinstance(base_layers, list):
        problems.append("the image's and the base's layer lists were not given")
    else:
        if layers[:len(base_layers)] != base_layers:
            problems.append("the study image is not built on the base image (its layers do not start with the base's)")
        extra = len(layers) - len(base_layers)
        if extra != reg["extra_layers"]:
            problems.append(f"the study image adds {extra} layers, registered {reg['extra_layers']}")
    cc = shutil.which("cc") or shutil.which("gcc")
    observed["c_compiler"] = cc
    if not cc:
        problems.append("no C compiler on PATH: TorchInductor would fall back to eager")
    for pkg, want in reg["packages"].items():
        try:
            got = importlib.metadata.version(pkg)
        except importlib.metadata.PackageNotFoundError:
            got = None
        observed.setdefault("packages", {})[pkg] = got
        if got != want:
            problems.append(f"{pkg} {got}, registered {want}")
    model = prereg["model"]
    snap = hf / "hub" / f"models--{model['id'].replace('/', '--')}" / "snapshots" / model["revision"]
    for name, key in (("modeling_minicpmo.py", "modeling_minicpmo_sha256"), ("utils.py", "utils_sha256")):
        got = observed.setdefault("remote_code", {})[name] = sha256_file(snap / name)
        if got != model[key]:
            problems.append(f"{snap / name}: sha256 {str(got)[:12]}, registered {model[key][:12]}")
    return {"ok": not problems, "problems": problems, "observed": observed}


def main() -> int:
    path = HERE / "prereg.json"
    raw = path.read_bytes()
    result = check(json.loads(raw), hashlib.sha256(raw).hexdigest(), dict(os.environ), Path("/app"), HERE,
                   Path(os.environ.get("HF_HOME", "/hf")))
    print(json.dumps(result, indent=1))
    return 0 if result["ok"] else 1


if __name__ == "__main__":
    sys.exit(main())
