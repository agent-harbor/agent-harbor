# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Token counts with the talker's own tokenizer.

The 4000-token context limit (../latency/README.md, "Context limit",
VMP-M6a) is MiniCPM-o 4.5's, so a talker summary is counted with
MiniCPM-o 4.5's tokenizer: `tokenizer.json` from openbmb/MiniCPM-o-4_5 at
the revision ../talker/minicpm.py pins (MODEL_REVISION). Only the tokenizer
files are fetched (about 11 MB), never the model weights, and the file's
sha256 is checked before use.

The talker inserts a system item as "(System note: <text>)" inside the user
turn (../talker/minicpm.py, `add_text`), so `talker_item()` builds that
exact text and `talker_item_tokens()` counts it.
"""

from __future__ import annotations

import hashlib
import os
import urllib.request
from pathlib import Path

MODEL_ID = "openbmb/MiniCPM-o-4_5"
REVISION = "d59117d19ddb8a28a62f1b5f4e3b34ac48d510a4"  # ../talker/minicpm.py MODEL_REVISION
FILES = {
    "tokenizer.json": "6d55eb34389b8c87403763cc1d80447d91c85c7cd39cd5e3c0dc2d49edad989d",
    "tokenizer_config.json": "cb1325fdb3b0b9f38b64607399d3e163fbe32bf49c273c229755a0dbce83f813",
}
# Outside the checkout and out of Spotlight; override with BRIEF_TOKENIZER_DIR.
DEFAULT_DIR = Path.home() / "vuc-work.noindex" / "c1" / "tokenizer"


def talker_item(summary: str) -> str:
    """The conversation item text the talker prefills for a system item."""
    return f"(System note: {summary})"


def _sha256(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def fetch(directory: Path) -> Path:
    """Make sure the pinned tokenizer files are in `directory`, downloading
    the missing ones from Hugging Face, and check their sha256."""
    directory.mkdir(parents=True, exist_ok=True)
    for name, digest in FILES.items():
        path = directory / name
        if not path.exists():
            url = f"https://huggingface.co/{MODEL_ID}/resolve/{REVISION}/{name}"
            tmp = path.with_suffix(".part")
            urllib.request.urlretrieve(url, tmp)
            tmp.rename(path)
        actual = _sha256(path)
        if actual != digest:
            raise RuntimeError(f"{path}: sha256 {actual} is not the pinned {digest} ({MODEL_ID}@{REVISION[:7]})")
    return directory / "tokenizer.json"


class TalkerTokenizer:
    """MiniCPM-o 4.5's tokenizer (Hugging Face `tokenizers`)."""

    def __init__(self, directory: Path | None = None):
        from tokenizers import Tokenizer  # the brief venv's dependency; not needed by the checker

        directory = directory or Path(os.environ.get("BRIEF_TOKENIZER_DIR", DEFAULT_DIR))
        self.path = fetch(directory)
        self.sha256 = FILES["tokenizer.json"]
        self._tok = Tokenizer.from_file(str(self.path))

    def count(self, text: str) -> int:
        return len(self._tok.encode(text, add_special_tokens=False).ids)

    def talker_item_tokens(self, summary: str) -> int:
        return self.count(talker_item(summary))


def recount(export_path: Path) -> list[str]:
    """Recount an export's token figures with the talker's tokenizer; the
    problems found (empty when every figure matches)."""
    import json

    export = json.loads(Path(export_path).read_text())
    tok = TalkerTokenizer()
    problems = []
    for s in export["situations"]:
        for field_name, text in (("summary_tokens", talker_item(s["summary"])), ("brief_tokens", s["brief_markdown"])):
            n = tok.count(text)
            if n != s[field_name]:
                problems.append(f"{s['id']}: {field_name} recorded {s[field_name]}, recounted {n}")
    return problems


if __name__ == "__main__":
    import sys

    if len(sys.argv) != 3 or sys.argv[1] != "recount":
        print("usage: tokens.py recount <export.json>")
        sys.exit(2)
    found = recount(Path(sys.argv[2]))
    for p in found:
        print(p)
    print(f"{sys.argv[2]}: {'token counts recounted, all match' if not found else f'{len(found)} mismatch(es)'}")
    sys.exit(1 if found else 0)
