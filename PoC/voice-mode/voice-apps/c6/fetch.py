#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""C6's pinned downloads (../p1b-preregistration.md § Voices; voices.json).

    fetch.py voices --out NEW_DIR        # every voice file at the pinned revision, sha256-checked
    fetch.py verify --dir DIR            # the voice files already in DIR, against voices.json
    fetch.py verify-features --dir DIR   # openWakeWord's feature files in DIR (C5's downloads)

`voices` refuses an existing directory, so nothing is downloaded over an
earlier copy. A file whose sha256 differs is deleted and the run fails;
nothing is used unless every file matches. Downloads are https only, and
redirects stay on https.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import sys
import urllib.error
import urllib.request
from pathlib import Path

HERE = Path(__file__).resolve().parent
VOICES = HERE / "voices.json"


def sha256(path: Path) -> str:
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


class HttpsOnly(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        if not newurl.startswith("https://"):
            raise urllib.error.URLError(f"refused a redirect off https: {newurl}")
        return super().redirect_request(req, fp, code, msg, headers, newurl)


def pinned_files(spec: dict) -> list[tuple[str, dict]]:
    return [(name, f) for v in spec["voices"] for name, f in v["files"].items()]


def problems_in(spec: dict, d: Path) -> list[str]:
    out = []
    for name, f in pinned_files(spec):
        p = d / name
        if not p.is_file():
            out.append(f"{name} is missing")
        elif p.stat().st_size != f["bytes"] or sha256(p) != f["sha256"]:
            out.append(f"{name} differs from voices.json")
    return out


def fetch_voices(spec: dict, out: Path) -> int:
    out.mkdir(parents=True, exist_ok=False)
    opener = urllib.request.build_opener(HttpsOnly)
    for name, f in pinned_files(spec):
        url = spec["url_template"].format(revision=spec["revision"], path=f["path"])
        dest = out / name
        with opener.open(url, timeout=300) as r, open(dest, "xb") as w:
            while chunk := r.read(1 << 20):
                w.write(chunk)
        if sha256(dest) != f["sha256"]:
            dest.unlink()
            print(f"{name}: sha256 differs from voices.json; deleted, nothing is used")
            return 1
        print(f"{name}: ok", flush=True)
    return 0


def verify_features(spec: dict, d: Path) -> list[str]:
    out = []
    for name, f in spec["openwakeword_features"]["files"].items():
        p = d / name
        if not p.is_file():
            out.append(f"{name} is missing")
        elif p.stat().st_size != f["bytes"] or sha256(p) != f["sha256"]:
            out.append(f"{name} differs from voices.json")
    return out


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    sub = ap.add_subparsers(dest="cmd", required=True)
    sub.add_parser("voices").add_argument("--out", type=Path, required=True)
    sub.add_parser("verify").add_argument("--dir", type=Path, required=True)
    sub.add_parser("verify-features").add_argument("--dir", type=Path, required=True)
    a = ap.parse_args(argv)
    spec = json.loads(VOICES.read_text())
    if a.cmd == "voices":
        return fetch_voices(spec, a.out)
    problems = problems_in(spec, a.dir) if a.cmd == "verify" else verify_features(spec, a.dir)
    print("\n".join(problems) if problems else "all files match voices.json")
    return 1 if problems else 0


if __name__ == "__main__":
    sys.exit(main())
