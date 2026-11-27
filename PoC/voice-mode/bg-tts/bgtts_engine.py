# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""BgTTS-38M-V2 on the CPU, loaded without unpickling code (safe_load.py).

The model is BgTTS's own architecture and sampler (model.py, tokenizer.py,
inference.py from beleata74/BgTTS-38M-V2 at the pinned revision, Apache-2.0),
imported only after pins.verify() has checked their sha256, and decoded to
24 kHz audio by MioCodec (safetensors). What differs from BgTTS's own
loader, `model.load_for_inference`: the checkpoint goes through
safe_load.load_checkpoint (an allow-list scan, then torch.load with
weights_only=True) instead of `torch.load(weights_only=False)`, and the
process runs with TORCH_FORCE_WEIGHTS_ONLY_LOAD=1 (safe_load.force_weights_only),
which also covers torchaudio's WavLM load inside MioCodec.

BgTTS clones the timbre of a reference recording. The reference here is
Piper bg_BG-dimitar (a CC0 voice) saying REFERENCE_TEXT, so the service
needs no recording of anyone and ships none; the voice is called "dimitar"
for both models. Its 128-value MioCodec global embedding is computed once,
at start-up.

Sampling follows the card's recommendation (temperature 0.3, top-k 250,
top-p 0.95, repetition penalty 1.1); each synthesis seeds torch with SEED
plus a counter, so a restart replays the same sequence of seeds.
"""

from __future__ import annotations

import os
import sys
import threading
from pathlib import Path

import numpy as np

import pins
import safe_load

REFERENCE_TEXT = "Добър ден. Това е кратък пример на моя глас за настройка на модела."
SAMPLING = {"temperature": 0.3, "top_k": 250, "top_p": 0.95, "rep_penalty": 1.1, "max_new_tokens": 512}
SEED = 20261127
RATE = 24000
CONFIG_KEYS = ("enc_vocab_size", "enc_d_model", "enc_n_heads", "enc_n_layers", "enc_d_ff", "max_text_len",
               "dec_vocab_size", "dec_d_model", "dec_n_heads", "dec_n_layers", "dec_d_ff", "max_audio_len", "dropout")


class BgTtsEngine:
    """load() once (blocking, seconds); then embed(reference) and synth(text) on one thread at a time."""

    def __init__(self, models_root: str | os.PathLike, threads: int = 4):
        self.root = Path(models_root)
        self.threads = threads
        self.model = self.tok = self.codec = self.speaker = None
        self._lock = threading.Lock()  # torch modules are used by one synthesis at a time
        self._count = 0

    def load(self) -> None:
        problems = pins.verify(self.root, ("bgtts", "miocodec", "wavlm"))
        if problems:
            raise RuntimeError("BgTTS files are not the pinned ones: " + "; ".join(problems))
        safe_load.force_weights_only()
        os.environ.setdefault("HF_HUB_OFFLINE", "1")
        import torch  # noqa: PLC0415 - only this model needs torch

        torch.set_num_threads(self.threads)
        torch.hub.set_dir(str(self.root / "torch-hub"))  # WavLM from the pinned file, never a download
        code_dir = str(self.root / pins.PINS["bgtts"]["dir"])
        if code_dir not in sys.path:
            sys.path.insert(0, code_dir)
        import model as bg_model  # noqa: PLC0415 - BgTTS's own module, sha256-checked above
        from miocodec import MioCodecModel  # noqa: PLC0415
        from tokenizer import TTSTokenizer  # noqa: PLC0415 - BgTTS's own module

        ckpt = safe_load.load_checkpoint(self.root / "bgtts" / "checkpoint_inference.pt")
        cfg = ckpt["config"]
        conf = bg_model.V6Config(**{k: cfg[k] for k in CONFIG_KEYS},
                                 speaker_emb_dim=cfg.get("speaker_emb_dim", bg_model.SPEAKER_EMB_DIM))
        self.model = bg_model.TTSEncoderDecoder(conf)
        self.model.load_state_dict(ckpt["model_state_dict"])
        self.model.eval()
        self.tok = TTSTokenizer()
        mio = self.root / pins.PINS["miocodec"]["dir"]
        self.codec = MioCodecModel.from_pretrained(config_path=str(mio / "config.yaml"),
                                                   weights_path=str(mio / "model.safetensors")).eval()

    def embed(self, reference: np.ndarray, rate: int):
        """The speaker embedding of `reference` (float mono at `rate`; resampled to 24 kHz)."""
        import torch  # noqa: PLC0415

        from resample import resample_float  # noqa: PLC0415

        x = resample_float(reference, rate, RATE).astype(np.float32)
        with self._lock, torch.inference_mode():
            feats = self.codec.encode(torch.from_numpy(x))
        return feats.global_embedding.squeeze().cpu()

    def set_speaker(self, reference: np.ndarray, rate: int) -> None:
        self.speaker = self.embed(reference, rate)

    def synth(self, text: str) -> np.ndarray:
        """The speech for `text`, float mono at 24 kHz (empty when nothing in it is speakable)."""
        import inference as bg_inf  # noqa: PLC0415 - BgTTS's own module (generate, _split_text)
        import torch  # noqa: PLC0415

        if self.speaker is None:
            raise RuntimeError("no speaker embedding: call set_speaker() first")
        with self._lock:
            self._count += 1
            torch.manual_seed(SEED + self._count)
            parts = []
            for chunk in bg_inf._split_text(text, self.tok):
                if not self.tok.encode_text(chunk):
                    continue  # no supported characters (generate() would refuse it)
                codes = bg_inf.generate(self.model, self.tok, chunk, self.speaker, device="cpu", **SAMPLING)
                if codes is None:
                    continue
                with torch.inference_mode():
                    wav = self.codec.decode(global_embedding=self.speaker, content_token_indices=codes.long())
                parts.append(wav.squeeze().cpu().float().numpy())
        return np.concatenate(parts) if parts else np.zeros(0, dtype=np.float32)
