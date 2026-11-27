#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The Bulgarian TTS candidates on m4's CPU (preregistration.md § TTS):
fetch each pinned model, synthesize the fixture's 30 B-mono and 40 B-mix
sentences (and the stress pairs, stress.py) to WAV files, and time each
synthesis for the real-time factor. Nothing is played.

    venv/bin/python tts.py fetch [--candidate NAME]
    venv/bin/python tts.py synth --candidate NAME [--limit N] [--out RUN.json]

The venv is ~/vuc-work.noindex/bg/venv (torch, transformers, piper-tts,
miocodec; ~/vuc-work.noindex/bg/venv-freeze.txt pins it). Every download
goes under ~/vuc-work.noindex/bg/ (MODELS, HF_HOME, TORCH_HOME), never
/tmp. Each file is fetched by its repository revision, and a weights file
with a published sha256 (the Hugging Face LFS oid) is refused when it does
not match.

Candidates (operator, 2026-11-26): Piper bg_BG-dimitar (medium), BgTTS-38M-V2,
and MMS-TTS `bul` for comparison only (CC-BY-NC-4.0, non-commercial). The
macOS Daria voice is the baseline, not a candidate.

Every candidate gets the same text, unchanged: the sentence as written
(`ref`, primary), and for B-mix also Daria's spoken form (`spoken`,
secondary). No transliteration or other preprocessing is added, so MMS-TTS
(whose vocabulary has Cyrillic letters only) silently drops Latin text; that
is a property being measured, not a defect to work around.

Timing: the wall time of the synthesis call alone (text in, waveform out;
not the model load, the resampling or the file write), after one warm-up
synthesis that is not recorded. RTF = synthesis seconds / output audio
seconds. Torch and onnxruntime run on the CPU with THREADS threads. The
host load (../latency/guard.host_load) is recorded before and after each
candidate's run, and the 1-minute load with every synthesis: m4 runs other
work, and its load inflates RTF.

Sampling: MMS-TTS (VITS) and BgTTS sample; each synthesis seeds torch with
SEED + its index. Piper samples inside its ONNX graph and cannot be seeded,
so its WAVs differ from run to run; every WAV's sha256 is recorded.

BgTTS clones a voice from reference audio. The reference is Daria (a stock
synthetic voice) saying SPEAKER_TEXT, a sentence outside the fixture, so no
real person's voice is used.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import subprocess
import sys
import time
import urllib.request
from pathlib import Path

HERE = Path(__file__).resolve().parent
WORK = Path(os.environ.get("VUC_BG_WORK", Path.home() / "vuc-work.noindex/bg"))
MODELS = WORK / "models"
TTS_DIR = WORK / "tts"
os.environ.setdefault("HF_HOME", str(WORK / "hf"))
os.environ.setdefault("TORCH_HOME", str(WORK / "torch-home"))
os.environ.setdefault("HF_HUB_DISABLE_TELEMETRY", "1")

for _p in (HERE, HERE.parent / "latency", HERE.parent / "conductor"):
    if str(_p) not in sys.path:
        sys.path.insert(0, str(_p))

import fixture  # noqa: E402

THREADS = 4
SEED = 20261126
SPEAKER_TEXT = "Добър ден. Това е кратък пример на моя глас за настройка на модела."
BGTTS_SAMPLING = {"temperature": 0.3, "top_k": 250, "top_p": 0.95, "rep_penalty": 1.1, "max_new_tokens": 512}
HF = "https://huggingface.co"

# What each candidate is, where it comes from and under which licence.
# `files`: (path in the repo, local name, sha256 or None). A None sha256 is a
# small text file the hub publishes no hash for; its hash is recorded at fetch.
CANDIDATES = {
    "piper-dimitar": {
        "label": "Piper bg_BG-dimitar (medium)",
        "repo": "rhasspy/piper-voices", "revision": "5ec43b186ef915a195d3ddbcfd9916e76c503c3f",
        "files": [("bg/bg_BG/dimitar/medium/bg_BG-dimitar-medium.onnx", "bg_BG-dimitar-medium.onnx",
                   "2305bc55def71c799fbfc866d15415f57a3465097b7bf9be41a14a26574ad6f3"),
                  ("bg/bg_BG/dimitar/medium/bg_BG-dimitar-medium.onnx.json", "bg_BG-dimitar-medium.onnx.json", None),
                  ("bg/bg_BG/dimitar/medium/MODEL_CARD", "MODEL_CARD", None)],
        "licence": {"voice": "dataset CC0 (MODEL_CARD: OHF-Voice/voice-datasets); fine-tuned from the rdh base "
                             "voice (CC0); the piper-voices repository is MIT",
                    "engine": "piper-tts 1.8.0, GPL-3.0-or-later (PyPI), with espeak-ng (GPL-3.0) for phonemes"},
        "commercial": "yes for the voice; the engine is GPL-3.0, so a product links it only as a separate process",
        "sample_rate": 22050,
    },
    "bgtts-38m-v2": {
        "label": "BgTTS-38M-V2",
        "repo": "didodo11/BgTTS-38M-V2", "revision": "37027a82a03156b90888c5d7ce500d02f1797455",
        "files": [("checkpoint_inference.pt", "checkpoint_inference.pt",
                   "b072815b1b915f2df60dc38d83bd9d524e9f67b76b64b91c36521dd59045a8ef"),
                  ("config.py", "config.py", None), ("model.py", "model.py", None),
                  ("tokenizer.py", "tokenizer.py", None), ("inference.py", "inference.py", None),
                  ("codec.py", "codec.py", None), ("README.md", "README.md", None)],
        "extra": [{"what": "MioCodec-25Hz-24kHz (the codec)", "repo": "Aratako/MioCodec-25Hz-24kHz",
                   "revision": "3a737f0de2c6324cb2fe40c1fbd1056c7add423d", "licence": "MIT",
                   "files": [("config.yaml", "config.yaml", None),
                             ("model.safetensors", "model.safetensors",
                              "60483759cde136451d53ff5a2f7e283c015758ab540de9037b5d4519366a7705")]},
                  {"what": "miocodec package", "source": "git+https://github.com/Aratako/MioCodec@"
                   "f41765d4d6f48649461fbb0c67add80169ce0f00", "licence": "MIT"},
                  {"what": "WavLM base+ (MioCodec's SSL encoder, torchaudio.pipelines.WAVLM_BASE_PLUS)",
                   "source": "download.pytorch.org via torchaudio 2.9.1", "licence": "MIT (microsoft/unilm)"}],
        "licence": {"model": "Apache-2.0 (model card; self-reported, community upload; the card's author is "
                             "beleata74, whose repo beleata74/BgTTS-38M-V2 is an older revision)",
                    "codec": "MIT"},
        "commercial": "yes by the stated licences; the training data is not documented on the card",
        "sample_rate": 24000,
    },
    "mms-tts-bul": {
        "label": "MMS-TTS bul (comparison only)",
        "repo": "facebook/mms-tts-bul", "revision": "dfe9ccab0c48071f4aed27413cf3b832f28a8b72",
        "files": [("model.safetensors", "model.safetensors",
                   "02073675d4cefa6655b4ef652128e0196ec26bfaafdb6f48e6452225807bc167"),
                  ("config.json", "config.json", None), ("vocab.json", "vocab.json", None),
                  ("tokenizer_config.json", "tokenizer_config.json", None),
                  ("special_tokens_map.json", "special_tokens_map.json", None), ("README.md", "README.md", None)],
        "licence": {"model": "CC-BY-NC-4.0", "engine": "transformers 4.57.3 (Apache-2.0)"},
        "commercial": "no (non-commercial licence): comparison only, never a product option",
        "sample_rate": 16000,
    },
}
BASELINE = "daria"


def sha256_of(path: Path) -> str:
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def free_gib() -> float:
    st = os.statvfs(str(WORK))
    return st.f_bavail * st.f_frsize / 2**30


def fetch_files(repo: str, revision: str, files: list, dest: Path, min_free_gib: float = 12.0) -> list[dict]:
    """Download each file at the pinned revision; refuse a hash mismatch."""
    dest.mkdir(parents=True, exist_ok=True)
    out = []
    for path, name, want in files:
        p = dest / name
        if not p.exists() or (want and sha256_of(p) != want):
            if free_gib() < min_free_gib:
                raise SystemExit(f"stopped: {free_gib():.1f} GiB free, under the {min_free_gib} GiB floor")
            tmp = p.with_suffix(p.suffix + ".part")
            urllib.request.urlretrieve(f"{HF}/{repo}/resolve/{revision}/{path}", tmp)
            tmp.replace(p)
        got = sha256_of(p)
        if want and got != want:
            p.unlink()
            raise SystemExit(f"{repo}@{revision}/{path}: sha256 {got}, expected {want}; removed")
        out.append({"path": path, "sha256": got, "bytes": p.stat().st_size, "url": f"{HF}/{repo}/blob/{revision}/{path}"})
    return out


def fetch(name: str) -> dict:
    c = CANDIDATES[name]
    rec = {"candidate": name, "repo": c["repo"], "revision": c["revision"],
           "files": fetch_files(c["repo"], c["revision"], c["files"], MODELS / name)}
    for ex in c.get("extra", []):
        if "repo" in ex:
            ex_rec = dict(ex, files=fetch_files(ex["repo"], ex["revision"], ex["files"], MODELS / name / "codec"))
            rec.setdefault("extra", []).append(ex_rec)
    if name == "bgtts-38m-v2":
        # WavLM base+ comes through torchaudio's own downloader (into TORCH_HOME).
        import torchaudio

        torchaudio.pipelines.WAVLM_BASE_PLUS.get_model()
        ck = Path(os.environ["TORCH_HOME"]) / "hub" / "checkpoints"
        rec.setdefault("extra", []).append({"what": "WavLM base+", "files": [
            {"path": p.name, "sha256": sha256_of(p), "bytes": p.stat().st_size} for p in sorted(ck.glob("*wavlm*"))]})
    return rec


# ---------------------------------------------------------------------------
# synthesizers: load() once, then synth(text, seed) -> (float32 mono, rate)
# ---------------------------------------------------------------------------


class Piper:
    def load(self):
        import onnxruntime
        from piper import PiperVoice

        d = MODELS / "piper-dimitar"
        self.voice = PiperVoice.load(d / "bg_BG-dimitar-medium.onnx", d / "bg_BG-dimitar-medium.onnx.json")
        opts = onnxruntime.SessionOptions()
        opts.intra_op_num_threads = THREADS
        opts.inter_op_num_threads = 1
        self.voice.session = onnxruntime.InferenceSession(str(d / "bg_BG-dimitar-medium.onnx"), sess_options=opts,
                                                          providers=["CPUExecutionProvider"])

    def synth(self, text: str, seed: int):
        import numpy as np

        chunks = list(self.voice.synthesize(text))
        rate = chunks[0].sample_rate if chunks else self.voice.config.sample_rate
        audio = np.concatenate([c.audio_float_array for c in chunks]) if chunks else np.zeros(0, dtype="float32")
        return audio.astype("float32"), rate


class Mms:
    def load(self):
        import torch
        from transformers import AutoTokenizer, VitsModel

        torch.set_num_threads(THREADS)
        d = MODELS / "mms-tts-bul"
        self.tok = AutoTokenizer.from_pretrained(d)
        self.model = VitsModel.from_pretrained(d).eval()

    def synth(self, text: str, seed: int):
        import torch

        torch.manual_seed(seed)
        inputs = self.tok(text, return_tensors="pt")
        if inputs["input_ids"].shape[1] == 0:
            import numpy as np

            return np.zeros(0, dtype="float32"), self.model.config.sampling_rate
        with torch.no_grad():
            wav = self.model(**inputs).waveform[0]
        return wav.numpy().astype("float32"), self.model.config.sampling_rate


class BgTts:
    """BgTTS-38M-V2 through its own code, loaded with weights_only=True: its
    load_for_inference unpickles with weights_only=False, which would run any
    code a checkpoint carries."""

    def load(self):
        import torch

        torch.set_num_threads(THREADS)
        d = MODELS / "bgtts-38m-v2"
        sys.path.insert(0, str(d))
        import model as bg_model  # noqa: PLC0415 - BgTTS's own module, from its pinned revision
        from miocodec import MioCodecModel
        from tokenizer import TTSTokenizer

        ckpt = torch.load(d / "checkpoint_inference.pt", map_location="cpu", weights_only=True)
        cfg = ckpt["config"]
        keys = ("enc_vocab_size", "enc_d_model", "enc_n_heads", "enc_n_layers", "enc_d_ff", "max_text_len",
                "dec_vocab_size", "dec_d_model", "dec_n_heads", "dec_n_layers", "dec_d_ff", "max_audio_len", "dropout")
        conf = bg_model.V6Config(**{k: cfg[k] for k in keys},
                                 speaker_emb_dim=cfg.get("speaker_emb_dim", bg_model.SPEAKER_EMB_DIM))
        self.model = bg_model.TTSEncoderDecoder(conf)
        self.model.load_state_dict(ckpt["model_state_dict"])
        self.model.eval()
        self.tok = TTSTokenizer()
        self.codec = MioCodecModel.from_pretrained(config_path=str(d / "codec" / "config.yaml"),
                                                   weights_path=str(d / "codec" / "model.safetensors")).eval()
        self.speaker = self.speaker_embedding()

    def speaker_embedding(self):
        """MioCodec's global embedding of Daria saying SPEAKER_TEXT (24 kHz)."""
        import soundfile as sf
        import torch

        ref = WORK / "bgtts-speaker-daria.wav"
        if not ref.exists():
            aiff = ref.with_suffix(".aiff")
            subprocess.run(["say", "-v", fixture.VOICE, "-o", str(aiff), SPEAKER_TEXT], check=True)
            subprocess.run(["afconvert", "-f", "WAVE", "-d", "LEI16@24000", "-c", "1", str(aiff), str(ref)], check=True)
            aiff.unlink()
        data, sr = sf.read(str(ref), dtype="float32")
        if sr != 24000:
            raise ValueError(f"{ref}: {sr} Hz, expected 24000")
        with torch.inference_mode():
            feats = self.codec.encode(torch.from_numpy(data))
        return feats.global_embedding.squeeze().cpu()

    def synth(self, text: str, seed: int):
        import inference as bg_inf  # noqa: PLC0415 - BgTTS's own module
        import numpy as np
        import torch

        torch.manual_seed(seed)
        parts = []
        for chunk in bg_inf._split_text(text, self.tok):
            codes = bg_inf.generate(self.model, self.tok, chunk, self.speaker, device="cpu", **BGTTS_SAMPLING)
            if codes is None:
                continue
            with torch.inference_mode():
                wav = self.codec.decode(global_embedding=self.speaker, content_token_indices=codes.long())
            parts.append(wav.squeeze().cpu().float().numpy())
        audio = np.concatenate(parts) if parts else np.zeros(0, dtype="float32")
        return audio, 24000


class Daria:
    """The baseline: macOS `say -v Daria -o` (timed as a whole, including its process start)."""

    def load(self):
        pass

    def synth(self, text: str, seed: int):
        import soundfile as sf

        out = WORK / "daria-tmp.aiff"
        subprocess.run(["say", "-v", fixture.VOICE, "-o", str(out), text], check=True)
        data, sr = sf.read(str(out), dtype="float32")
        out.unlink()
        return data, sr


SYNTHS = {"piper-dimitar": Piper, "bgtts-38m-v2": BgTts, "mms-tts-bul": Mms, BASELINE: Daria}


def jobs(limit: int | None = None) -> list[dict]:
    """The pre-registered synthesis list: every B-mono sentence once (its
    text), every B-mix sentence twice (form `ref`, then form `spoken`)."""
    out = []
    for it in fixture.items():
        if it["set"] == "mono":
            out.append({"id": it["id"], "form": "ref", "text": it["ref"]})
        elif it["set"] == "mix":
            out.append({"id": it["id"], "form": "ref", "text": it["ref"]})
            out.append({"id": it["id"], "form": "spoken", "text": it["spoken"]})
    return out[:limit] if limit else out


def write_wavs(audio, rate: int, native: Path, wav16: Path) -> None:
    """The native-rate WAV (kept for a human listener off this host) and a
    16 kHz mono PCM16 copy for the STT round trip (afconvert, as the fixture)."""
    import soundfile as sf

    native.parent.mkdir(parents=True, exist_ok=True)
    sf.write(str(native), audio, rate, subtype="PCM_16")
    subprocess.run(["afconvert", *fixture.AFCONVERT_ARGS, str(native), str(wav16)], check=True)


def run_synthesis(name: str, job_list: list[dict], out_dir: Path) -> dict:
    import guard

    synth = SYNTHS[name]()
    t0 = time.perf_counter()
    synth.load()
    load_secs = time.perf_counter() - t0
    synth.synth("Загряване.", SEED - 1)  # warm-up, not recorded
    rec = {"candidate": name, "threads": THREADS, "seed": SEED, "load_secs": round(load_secs, 3),
           "load_before": guard.host_load(), "started": round(time.time(), 3), "items": []}
    for k, j in enumerate(job_list):
        load1 = os.getloadavg()[0]
        t = time.perf_counter()
        audio, rate = synth.synth(j["text"], SEED + k)
        secs = time.perf_counter() - t
        native = out_dir / "native" / f"{j['id']}-{j['form']}.wav"
        wav16 = out_dir / f"{j['id']}-{j['form']}.wav"
        dur = len(audio) / rate if rate else 0.0
        if dur > 0:
            write_wavs(audio, rate, native, wav16)
        rec["items"].append({**j, "seed": SEED + k, "synth_secs": round(secs, 4), "audio_secs": round(dur, 4),
                             "rtf": round(secs / dur, 4) if dur > 0 else None, "rate": rate, "m4_load1": round(load1, 2),
                             "wav": wav16.name if dur > 0 else None,
                             "sha256": fixture.cm.sha256_of(wav16) if dur > 0 else None})
        print(f"{name} {k + 1}/{len(job_list)} {j['id']}-{j['form']} rtf {rec['items'][-1]['rtf']}", flush=True)
    rec.update(load_after=guard.host_load(), finished=round(time.time(), 3))
    return rec


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    sub = ap.add_subparsers(dest="cmd", required=True)
    f = sub.add_parser("fetch")
    f.add_argument("--candidate", choices=list(CANDIDATES))
    s = sub.add_parser("synth")
    s.add_argument("--candidate", required=True, choices=list(SYNTHS))
    s.add_argument("--limit", type=int)
    s.add_argument("--out")
    a = ap.parse_args(argv)
    if a.cmd == "fetch":
        recs = [fetch(n) for n in ([a.candidate] if a.candidate else CANDIDATES)]
        out = WORK / "runs" / "fetch.json"
        out.parent.mkdir(parents=True, exist_ok=True)
        old = json.loads(out.read_text()) if out.exists() else {}
        old.update({r["candidate"]: r for r in recs})
        out.write_text(json.dumps(old, indent=1) + "\n")
        print(json.dumps(recs, indent=1))
        return 0
    if a.cmd == "synth":
        out_dir = TTS_DIR / a.candidate
        rec = run_synthesis(a.candidate, jobs(a.limit), out_dir)
        out = Path(a.out) if a.out else WORK / "runs" / f"tts-{a.candidate}{'-dev' if a.limit else ''}.json"
        out.parent.mkdir(parents=True, exist_ok=True)
        out.write_text(json.dumps(rec, indent=1, ensure_ascii=False) + "\n")
        print(f"wrote {out}")
        return 0
    return 1


if __name__ == "__main__":
    sys.exit(main())
