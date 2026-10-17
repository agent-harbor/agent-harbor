#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Kyutai Moshi (MLX) full-duplex speech-to-speech prototype.
#
#   ./run.sh                     start the local web UI on http://localhost:8998
#   ./run.sh file IN.wav OUT.wav offline: feed a WAV, write Moshi's reply to OUT.wav
#   ./run.sh setup               only create the venv and download the model
#   ./run.sh bench               time Mimi encode/decode and one LM step (real-time check)
#
# Environment knobs:
#   MOSHI_QUANT=4|8          weight quantization (default 4, see README)
#   MOSHI_VOICE=moshiko|moshika   male / female voice (default moshiko)
#   MOSHI_PORT=8998          web UI port
#   MOSHI_STEPS=7500         frames per server run (12.5 frames/s, so ~10 min)
#   MOSHI_TIMING=0           the stock server, without the live timing readout
#   MOSHI_PAD_SECONDS=12     silence appended to the input in file mode
#
# uv and Python come from the dev shell in ../flake.nix (../.envrc); the
# script enters it through direnv when started outside it.
set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
if [[ -z "${PORTAUDIO_LIB:-}" ]] || ! command -v uv >/dev/null; then
  exec direnv exec "${HERE}/.." "$0" "$@"
fi
CACHE="${HOME}/.cache/agent-harbor/voice-poc/moshi"
QUANT="${MOSHI_QUANT:-4}"
VOICE="${MOSHI_VOICE:-moshiko}"
PORT="${MOSHI_PORT:-8998}"
STEPS="${MOSHI_STEPS:-7500}"
REPO="kyutai/${VOICE}-mlx-q${QUANT}"

export UV_PROJECT_ENVIRONMENT="${CACHE}/venv"
export UV_CACHE_DIR="${CACHE}/uv-cache"
export HF_HOME="${CACHE}/hf"
export HF_HUB_DISABLE_TELEMETRY=1
export PYTHONUNBUFFERED=1
mkdir -p "${CACHE}"

# Create/refresh the venv from uv.lock (fast no-op when already in sync).
uv sync --project "${HERE}" --frozen --quiet
PY="${UV_PROJECT_ENVIRONMENT}/bin/python"

download() {
  "${PY}" - "${REPO}" <<'EOF'
import sys, huggingface_hub as h
repo = sys.argv[1]
quant = repo.rsplit("-q", 1)[1]
for f in ("tokenizer_spm_32k_3.model",
          "tokenizer-e351c8d8-checkpoint125.safetensors",
          f"model.q{quant}.safetensors"):
    print(h.hf_hub_download(repo, f))
print(h.hf_hub_download("kyutai/moshi-artifacts", "dist.tgz"))
EOF
}

# The *-mlx-q* repos ship no config.json; run_inference needs one.  This is
# the Moshi v0.1 architecture (identical to moshi_mlx.models.config_v0_1()).
write_config() {
  cat >"${CACHE}/moshi-v0.1-config.json" <<'EOF'
{
  "dim": 4096, "num_heads": 32, "num_layers": 32, "causal": true,
  "layer_scale": null, "context": 3000, "max_period": 10000,
  "positional_embedding": "rope",
  "depformer_dim": 1024, "depformer_num_heads": 16, "depformer_num_layers": 6,
  "depformer_dim_feedforward": 4096, "depformer_pos_emb": "none",
  "dep_q": 8, "n_q": 16, "card": 2048, "text_card": 32000,
  "delays": [0, 0, 1, 1, 1, 1, 1, 1, 1, 0, 1, 1, 1, 1, 1, 1, 1],
  "mimi_name": "tokenizer-e351c8d8-checkpoint125.safetensors",
  "tokenizer_name": "tokenizer_spm_32k_3.model",
  "moshi_name": "model.q__QUANT__.safetensors"
}
EOF
  sed -i '' "s/__QUANT__/${QUANT}/" "${CACHE}/moshi-v0.1-config.json"
}

case "${1:-web}" in
setup)
  download
  ;;
web)
  download >/dev/null
  echo "Moshi (${REPO}) -> open http://localhost:${PORT} and allow the microphone."
  echo "Use headphones: Moshi has no echo cancellation of its own. Ctrl-C to stop."
  # timed_web.py: the stock server plus a live timing readout (MOSHI_TIMING=0 for the stock one).
  if [ "${MOSHI_TIMING:-1}" = 0 ]; then server=(-m moshi_mlx.local_web); else server=("${HERE}/timed_web.py"); fi
  exec "${PY}" "${server[@]}" -q "${QUANT}" --hf-repo "${REPO}" \
    --port "${PORT}" --steps "${STEPS}" --no-browser
  ;;
file)
  in="${2:?usage: run.sh file IN.wav OUT.wav}"
  out="${3:?usage: run.sh file IN.wav OUT.wav}"
  download >/dev/null
  write_config
  padded="${CACHE}/last-input-padded.wav"
  # Moshi only produces as many frames as it is fed, so append silence to
  # give it room to answer after the prompt ends.
  "${PY}" - "${in}" "${padded}" "${MOSHI_PAD_SECONDS:-12}" <<'EOF'
import sys, numpy as np, sphn
pcm, _ = sphn.read(sys.argv[1], sample_rate=24000)
pad = np.zeros((pcm.shape[0], int(float(sys.argv[3]) * 24000)), dtype=pcm.dtype)
sphn.write_wav(sys.argv[2], np.concatenate([pcm, pad], axis=-1)[0], 24000)
EOF
  "${PY}" -m moshi_mlx.run_inference --hf-repo "${REPO}" \
    --lm-config "${CACHE}/moshi-v0.1-config.json" "${padded}" "${out}"
  ;;
bench)
  # Real-time check: one 80 ms frame needs Mimi encode + LM step + Mimi
  # decode.  The web UI runs the LM on the GPU and Mimi (rustymimi) on the
  # CPU in separate processes, so each must stay under 80 ms on its own.
  download >/dev/null
  "${PY}" - "${REPO}" "${QUANT}" <<'EOF'
import sys, time, numpy as np, mlx.core as mx, mlx.nn as nn, rustymimi
import huggingface_hub as h
from moshi_mlx import models, utils
repo, q = sys.argv[1], int(sys.argv[2])
def stats(name, ts):
    ts = np.array(ts[20:]) * 1000
    print(f"{name:13s} median {np.median(ts):6.1f} ms  p90 {np.percentile(ts, 90):6.1f} ms  (budget 80 ms)")
mimi = rustymimi.Tokenizer(h.hf_hub_download(repo, "tokenizer-e351c8d8-checkpoint125.safetensors"), num_codebooks=8)
enc, dec = [], []
for _ in range(100):
    pcm = (np.random.randn(1, 1, 1920) * 0.01).astype(np.float32)
    t = time.time(); codes = mimi.encode_step(pcm); enc.append(time.time() - t)
    t = time.time(); mimi.decode_step(np.array(codes).astype(np.uint32)); dec.append(time.time() - t)
lm = models.Lm(models.config_v0_1()); lm.set_dtype(mx.bfloat16)
nn.quantize(lm, bits=q, group_size=32 if q == 4 else 64)
lm.load_weights(h.hf_hub_download(repo, f"model.q{q}.safetensors"), strict=True); lm.warmup()
gen = models.LmGen(model=lm, max_steps=200, text_sampler=utils.Sampler(), audio_sampler=utils.Sampler(), check=False)
steps = []
for _ in range(150):
    x = mx.array(np.random.randint(0, 2048, (1, 8)).astype(np.uint32))
    t = time.time(); mx.eval(gen.step(x)); steps.append(time.time() - t)
stats("mimi encode", enc); stats("mimi decode", dec); stats(f"LM step q{q}", steps)
EOF
  ;;
*)
  sed -n '5,17p' "$0"
  exit 2
  ;;
esac
