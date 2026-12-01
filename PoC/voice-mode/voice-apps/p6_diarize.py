#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""VA-P6's optional path: household voices found in ambient living-room audio.

    p6_diarize.py run   --wav LONG.wav --out DIR [--threshold 0.4 | --num-speakers N]
    p6_diarize.py takes --cluster-dir DIR/<label> --out SET_DIR

The operator records the room himself, in a session he starts, on the
endpoint phone. Agents record nothing and play nothing. Everything here runs
on the host that keeps the audio; only per-take scores leave it
(p6-preregistration.md § The diarization path).

- `run` diarizes the recording: pyannote segmentation 3.0 finds the speech
  and the speaker changes, TitaNet-small embeds each piece, and the pieces
  are clustered, either at a distance threshold or into N speakers
  (sherpa-onnx OfflineSpeakerDiarization,
  https://k2-fsa.github.io/sherpa/onnx/speaker-diarization/index.html). Each
  cluster's pieces of at least MIN_SEG_S are written to
  DIR/cluster-NN/seg-NNNN.wav, with DIR/clusters.json listing every piece's
  start and end. The operator listens to the clusters himself and renames
  each folder he recognises to a label (`adult2`, `child1`, never a name),
  or deletes it, and deletes every piece in it that is someone else. On a
  synthetic room of three voices (four and a half minutes) the clusters at
  threshold 0.4 were 75–85 % one speaker, so this pruning is not optional:
  a stray piece in the enrollment passages poisons the profile.
- `takes` turns one labelled cluster into p6_gate.py takes, in time order:
  pieces are joined into three enrollment passages of about ENROLL_S each,
  the next five pieces are the calibration takes, and up to TEST_N pieces
  after them are test takes. Nothing is chosen by score.
"""

from __future__ import annotations

import argparse
import json
import re
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
from p6_fixture import read_wav, write_wav  # noqa: E402

MODELS = Path.home() / ".cache" / "agent-harbor" / "voice-poc" / "voice-apps" / "va-p6" / "models"
SEGMENTATION = MODELS / "sherpa-onnx-pyannote-segmentation-3-0" / "model.onnx"
EMBEDDING = MODELS / "nemo_en_titanet_small.onnx"
SR = 16000
MIN_SEG_S = 1.0       # shorter pieces hold too little voice to embed reliably
ENROLL_S = 10.0
CALIB_N = 5
TEST_N = 20
GAP_S = 0.3


def cmd_run(a) -> int:
    import sherpa_onnx
    cfg = sherpa_onnx.OfflineSpeakerDiarizationConfig(
        segmentation=sherpa_onnx.OfflineSpeakerSegmentationModelConfig(
            pyannote=sherpa_onnx.OfflineSpeakerSegmentationPyannoteModelConfig(model=str(SEGMENTATION)),
            num_threads=1),
        embedding=sherpa_onnx.SpeakerEmbeddingExtractorConfig(model=str(EMBEDDING), num_threads=1),
        clustering=sherpa_onnx.FastClusteringConfig(num_clusters=a.num_speakers or -1, threshold=a.threshold),
        min_duration_on=0.3, min_duration_off=0.5)
    if not cfg.validate():
        print("the diarization models are missing or invalid")
        return 1
    sd = sherpa_onnx.OfflineSpeakerDiarization(cfg)
    x = read_wav(a.wav)
    segs = sd.process(x).sort_by_start_time()
    clusters: dict[int, list[dict]] = {}
    for s in segs:
        clusters.setdefault(s.speaker, []).append({"start": round(s.start, 2), "end": round(s.end, 2)})
    summary = {}
    for spk, pieces in sorted(clusters.items()):
        d = a.out / f"cluster-{spk:02d}"
        kept = 0
        for p in pieces:
            if p["end"] - p["start"] < MIN_SEG_S:
                continue
            write_wav(d / f"seg-{kept:04d}.wav", x[int(p["start"] * SR):int(p["end"] * SR)])
            p["file"] = f"seg-{kept:04d}.wav"
            kept += 1
        summary[f"cluster-{spk:02d}"] = {"pieces": pieces, "kept": kept,
                                          "speech_s": round(sum(p["end"] - p["start"] for p in pieces), 1)}
    a.out.mkdir(parents=True, exist_ok=True)
    (a.out / "clusters.json").write_text(json.dumps(
        {"wav": str(a.wav), "seconds": round(len(x) / SR, 1), "threshold": a.threshold,
         "num_speakers": a.num_speakers, "clusters": summary}, indent=1))
    for name, c in summary.items():
        print(f"{name}: {c['kept']} pieces kept, {c['speech_s']} s of speech")
    return 0


def cmd_takes(a) -> int:
    import numpy as np
    files = sorted(f for f in a.cluster_dir.glob("seg-*.wav") if re.match(r"seg-\d{4}\.wav$", f.name))
    pieces = [read_wav(f) for f in files]
    gap = np.zeros(int(GAP_S * SR), dtype=np.float32)
    enroll, cur, k = [], [], 0
    while len(enroll) < 3 and k < len(pieces):
        cur.append(pieces[k])
        k += 1
        if sum(len(p) for p in cur) >= ENROLL_S * SR:
            enroll.append(cur)
            cur = []
    calib = pieces[k:k + CALIB_N]
    test = pieces[k + CALIB_N:k + CALIB_N + TEST_N]
    if len(enroll) < 3 or len(calib) < CALIB_N or not test:
        print(f"{a.cluster_dir}: too little speech ({len(pieces)} pieces) for 3 passages, "
              f"{CALIB_N} calibration takes and test takes")
        return 1
    d = a.out / a.cluster_dir.name
    for n, ps in enumerate(enroll):
        write_wav(d / f"enroll-{n:02d}.wav", np.concatenate([y for p in ps for y in (p, gap)][:-1]))
    for n, p in enumerate(calib):
        write_wav(d / f"calib-{n:02d}.wav", p)
    for n, p in enumerate(test):
        write_wav(d / f"test-{n:02d}.wav", p)
    print(f"{d}: 3 enrollment passages, {len(calib)} calibration and {len(test)} test takes")
    return 0


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    sub = ap.add_subparsers(dest="cmd", required=True)
    r = sub.add_parser("run")
    r.add_argument("--wav", type=Path, required=True)
    r.add_argument("--out", type=Path, required=True)
    r.add_argument("--threshold", type=float, default=0.4, help="clustering distance, used when N isn't given")
    r.add_argument("--num-speakers", type=int)
    t = sub.add_parser("takes")
    t.add_argument("--cluster-dir", type=Path, required=True)
    t.add_argument("--out", type=Path, required=True)
    a = ap.parse_args(argv)
    return cmd_run(a) if a.cmd == "run" else cmd_takes(a)


if __name__ == "__main__":
    sys.exit(main())
