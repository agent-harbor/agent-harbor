#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The bake-off's weight pins (pins.json): where each file comes from, by
revision, and its sha256 (preregistration.md § Candidates: "each weight file's
sha256 is recorded in pins.json ... A weight that doesn't match refuses the run").

    python3 pins.py urls   [--candidate ID]              # what to download, by revision, and where to put it
    python3 pins.py fill   --root DIR [--candidate ID]   # write the sha256 of the downloaded files into pins.json
    python3 pins.py verify --root DIR --candidate ID [--json]
    python3 pins.py verify --candidate drama --hf-cache DIR [--json]

`fill` never trusts a download on its own: each file must equal the hub's own
record of the pinned revision (the LFS sha256 for a weight file, the git blob
id for a small file, both taken from the Hugging Face API when pins.json was
written) before its sha256 is written. It downloads nothing.

`verify` checks the files under --root against pins.json and exits 1 on any
missing file, unfilled sha256 or mismatch. `--json` prints a report that
bench.py reads (it runs `verify` through the command it is given, so the check
happens where the weights are: on the executor, or in the container).

`drama` is served by the operator's own server from its own Hugging Face cache,
read-only to the bake-off (preregistration.md § Drama 3). Its check reads the
cache snapshot of the pinned revision; a file it cannot read is reported as
"unreadable" and is not a problem (the export says so), while a readable file
that differs is.

Standard library only.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
PINS = HERE / "pins.json"
HF = "https://huggingface.co"
FILL_MARK = "FILLED AT FETCH"
UNREADABLE = "unreadable"
CANDIDATES = ("zonos", "omni-bg", "higgs", "supertonic", "bgtts", "piper", "drama")


def load(path: Path = PINS) -> dict:
    return json.loads(path.read_text(encoding="utf-8"))


def save(pins: dict, path: Path = PINS) -> None:
    path.write_text(json.dumps(pins, indent=1, ensure_ascii=False) + "\n", encoding="utf-8")


def sha256_of(path: Path) -> str:
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def git_blob_of(path: Path) -> str:
    """The git object id of a file's content (sha1 of "blob <size>\\0" + content), as the hub lists it."""
    data = path.read_bytes()
    return hashlib.sha1(b"blob %d\0" % len(data) + data).hexdigest()


def url_of(f: dict) -> str:
    return f.get("url") or f"{HF}/{f['repo']}/resolve/{f['revision']}/{f['path']}"


def hub_problem(f: dict, p: Path, sha: str) -> str | None:
    """Why a local file is not the hub's file at the pinned revision (None when it is, or the hub gave no id)."""
    if f.get("hub_lfs_sha256") and sha != f["hub_lfs_sha256"]:
        return f"{p}: sha256 {sha}, the hub's LFS sha256 at {f['revision'][:12]} is {f['hub_lfs_sha256']}"
    if f.get("hub_git_blob") and git_blob_of(p) != f["hub_git_blob"]:
        return f"{p}: git blob differs from the hub's {f['hub_git_blob']} at {f['revision'][:12]}"
    return None


def expected(f: dict) -> str | None:
    return f.get("sha256")


def run_problems(pins: dict, candidate: str) -> list[str]:
    """Why pins.json does not allow a measured run of this candidate (empty when it does): every
    sha256 must be filled (drama's are checked against the hub's record instead, read-only)."""
    c = pins["candidates"].get(candidate)
    if c is None:
        return [f"{candidate}: not in pins.json"]
    p = []
    if candidate != "drama":  # drama's weights are checked against the hub's record, read-only (verify_cache)
        unfilled = [f["path"] for f in c["files"] if not f.get("sha256")]
        if unfilled:
            p.append(f"{candidate}: {len(unfilled)} file(s) have no sha256 yet ({FILL_MARK}): {unfilled[:3]}")
    return p


def verify(pins: dict, candidate: str, root: Path) -> dict:
    """Check the files of one candidate under `root` (its local layout). The report: sha256 per local
    path (unique, unlike repository paths: bgtts has two README.md) and problems."""
    files, problems = {}, []
    for f in pins["candidates"][candidate]["files"]:
        p = Path(root) / f["local"]
        if not p.is_file():
            problems.append(f"{p}: missing (download {url_of(f)})")
            files[f["local"]] = None
            continue
        got = sha256_of(p)
        files[f["local"]] = got
        want = expected(f)
        if want is None:
            problems.append(f"{p}: no sha256 in pins.json yet ({FILL_MARK})")
        elif got != want:
            problems.append(f"{p}: sha256 {got}, pinned {want}")
    return {"candidate": candidate, "root": str(root), "files": files, "unreadable": [], "problems": problems}


def snapshot_dir(cache: Path, repo: str, revision: str) -> Path:
    """The Hugging Face hub cache's snapshot of one revision (huggingface_hub's cache layout:
    https://huggingface.co/docs/huggingface_hub/guides/manage-cache)."""
    return Path(cache) / ("models--" + repo.replace("/", "--")) / "snapshots" / revision


def verify_cache(pins: dict, candidate: str, cache: Path) -> dict:
    """Read-only check of a server's Hugging Face cache: unreadable files are recorded, never a problem;
    a readable file that differs from the pinned (or hub-recorded) sha256 is."""
    c = pins["candidates"][candidate]
    files, unreadable, problems = {}, [], []
    for f in c["files"]:
        p = snapshot_dir(cache, f["repo"], f["revision"]) / f["path"]
        try:
            got = sha256_of(p)
        except OSError as e:
            files[f["local"]] = UNREADABLE
            unreadable.append(f"{p}: {type(e).__name__}")
            continue
        files[f["local"]] = got
        want = f.get("sha256") or f.get("hub_lfs_sha256")
        if want and got != want:
            problems.append(f"{p}: sha256 {got}, pinned {want}")
        elif not want and f.get("hub_git_blob") and git_blob_of(p) != f["hub_git_blob"]:
            problems.append(f"{p}: git blob differs from the hub's {f['hub_git_blob']}")
    return {"candidate": candidate, "hf_cache": str(cache), "files": files, "unreadable": unreadable,
            "problems": problems}


def fill(pins: dict, root: Path, candidates) -> tuple[int, list[str]]:
    """Write the sha256 of each downloaded file that matches the hub's record; refuse any that does not.

    Nothing is written when any file is refused, so a bad download cannot leave
    a partly filled pins.json behind."""
    filled, problems = 0, []
    updates = []
    for cand in candidates:
        if cand == "drama":
            continue  # read in place from the operator's cache, never downloaded by the bake-off
        for f in pins["candidates"][cand]["files"]:
            p = Path(root) / f["local"]
            if not p.is_file():
                if not f.get("sha256"):
                    problems.append(f"{p}: missing (download {url_of(f)})")
                continue
            got = sha256_of(p)
            if f.get("sha256"):
                if got != f["sha256"]:
                    problems.append(f"{p}: sha256 {got}, pinned {f['sha256']}")
                continue
            why = hub_problem(f, p, got)
            if why:
                problems.append(why)
            else:
                updates.append((f, got))
    if problems:
        return 0, problems
    for f, got in updates:
        f["sha256"] = got
        filled += 1
    return filled, []


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    sub = ap.add_subparsers(dest="cmd", required=True)
    u = sub.add_parser("urls")
    u.add_argument("--candidate", choices=CANDIDATES)
    f = sub.add_parser("fill")
    f.add_argument("--root", type=Path, required=True)
    f.add_argument("--candidate", choices=CANDIDATES, action="append")
    v = sub.add_parser("verify")
    v.add_argument("--candidate", choices=CANDIDATES, required=True)
    v.add_argument("--root", type=Path)
    v.add_argument("--hf-cache", type=Path, help="drama: the Hugging Face cache its server reads (read-only)")
    v.add_argument("--json", action="store_true")
    ap.add_argument("--pins", type=Path, default=PINS)
    a = ap.parse_args(argv)
    pins = load(a.pins)
    if a.cmd == "urls":
        for cand in [a.candidate] if a.candidate else CANDIDATES:
            for x in pins["candidates"][cand]["files"]:
                print(f"{cand}\t{url_of(x)}\t{x['local']}")
        return 0
    if a.cmd == "fill":
        n, problems = fill(pins, a.root, a.candidate or [c for c in CANDIDATES if c != "drama"])
        if problems:
            print("refused, pins.json unchanged:\n  " + "\n  ".join(problems), file=sys.stderr)
            return 1
        save(pins, a.pins)
        print(f"filled {n} sha256 value(s) in {a.pins}")
        return 0
    if a.candidate == "drama":
        if not a.hf_cache:
            ap.error("drama: --hf-cache DIR")
        rep = verify_cache(pins, "drama", a.hf_cache)
    else:
        if not a.root:
            ap.error("--root DIR")
        rep = verify(pins, a.candidate, a.root)
    if a.json:
        print(json.dumps(rep, indent=1))
    else:
        for x in rep["problems"] + [f"{u} ({UNREADABLE}, recorded)" for u in rep["unreadable"]]:
            print(x)
    return 1 if rep["problems"] else 0


if __name__ == "__main__":
    sys.exit(main())
