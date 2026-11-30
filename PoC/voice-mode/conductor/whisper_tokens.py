# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Whisper prompt tokens, counted as faster-whisper counts a prompt.

voice-stt (speaches on faster-whisper) encodes a prompt as `" " + prompt.strip()` and keeps
only its last `max_length // 2 - 1` = 223 tokens
(https://github.com/SYSTRAN/faster-whisper/blob/master/faster_whisper/transcribe.py,
`get_prompt` and the `initial_prompt` encoding). A Bulgarian call's STT prompt is filled up to
that limit (call_mode.CallLanguage.stt_prompt), so it needs the same count.

The vocabulary is Whisper's multilingual BPE (`multilingual.tiktoken`, the text tokens of
openai/whisper-large-v3's tokenizer), read with tiktoken. It is mlx-whisper's copy of the file,
which the conductor's environment already installs on macOS arm64. Its sha256 is checked before
use. The package is located without importing it, which would load MLX (about a second).
`WHISPER_TIKTOKEN_VOCAB` points at another copy of the same file.

On 2026-11-28 these counts matched the Hugging Face tokenizer's counts that the Bulgarian
brief-terms comparison used (../bulgarian/realvoice/), for all 7395 prompts it counted.

Text is encoded as ordinary text: a literal "<|en|>" in a prompt counts as text, not as a
special token. Call-brief terms do not contain such strings.
"""

from __future__ import annotations

import base64
import hashlib
import importlib.util
import os
from functools import lru_cache
from pathlib import Path
from typing import Callable

LIMIT = 223  # faster-whisper's prompt tokens: max_length (448) // 2 - 1
VOCAB_ENV = "WHISPER_TIKTOKEN_VOCAB"
VOCAB_SHA256 = "b34b360dbb493e781e479794586d661700670d65564001f23024971d1f2fa126"  # mlx-whisper 0.4.3
# openai/whisper's tokenizer.py pattern (mlx_whisper/tokenizer.py, get_encoding).
_PAT = r"""'s|'t|'re|'ve|'m|'ll|'d| ?\p{L}+| ?\p{N}+| ?[^\s\p{L}\p{N}]+|\s+(?!\S)|\s+"""


class Unavailable(RuntimeError):
    """No usable Whisper vocabulary: the package or file is missing, or the file is not the pinned one."""


def vocab_path() -> Path:
    """The vocabulary file: `WHISPER_TIKTOKEN_VOCAB`, else mlx-whisper's own copy."""
    if os.environ.get(VOCAB_ENV):
        return Path(os.environ[VOCAB_ENV])
    try:
        spec = importlib.util.find_spec("mlx_whisper")
    except (ImportError, ValueError) as e:
        raise Unavailable(f"mlx-whisper cannot be located: {e}") from e
    if spec is None or not spec.submodule_search_locations:
        raise Unavailable("mlx-whisper is not installed (a macOS arm64 dependency); set " + VOCAB_ENV)
    return Path(list(spec.submodule_search_locations)[0]) / "assets" / "multilingual.tiktoken"


@lru_cache(maxsize=4)
def _encoder(path: str):
    # The file is checked against its pin before tiktoken is imported: the check needs only
    # hashlib, so a wrong or unreadable vocabulary is refused for what it is on every host,
    # including one without tiktoken (nixos-ci-bare-002's conductor venv has none).
    try:
        data = Path(path).read_bytes()
    except OSError as e:
        raise Unavailable(f"the Whisper vocabulary cannot be read: {e}") from e
    digest = hashlib.sha256(data).hexdigest()
    if digest != VOCAB_SHA256:
        raise Unavailable(f"{path}: sha256 {digest} is not the pinned {VOCAB_SHA256}")
    try:
        import tiktoken  # noqa: PLC0415 - mlx-whisper's dependency; only a Bulgarian call with brief terms needs it
    except ImportError as e:
        raise Unavailable(f"tiktoken is not installed: {e}") from e
    ranks = {base64.b64decode(token): int(rank)
             for token, rank in (line.split() for line in data.decode("ascii").splitlines() if line)}
    return tiktoken.Encoding(name="whisper-multilingual", pat_str=_PAT, mergeable_ranks=ranks, special_tokens={})


def counter() -> Callable[[str], int]:
    """A function giving a prompt's tokens as faster-whisper counts them. Raises Unavailable."""
    enc = _encoder(str(vocab_path()))
    return lambda prompt: len(enc.encode_ordinary(" " + prompt.strip()))
