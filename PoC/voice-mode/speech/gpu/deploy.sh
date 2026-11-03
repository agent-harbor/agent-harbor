#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Deploy the speech services to gpu-server-002 (GPU 1 only) over ssh.
#
#   ./deploy.sh            pull images, (re)create both containers, wait until healthy
#   ./deploy.sh status     containers, GPU memory, health
#   ./deploy.sh logs       last log lines of both containers
#   ./deploy.sh down       stop and remove both containers (volumes stay)
#
# Containers (both --restart unless-stopped, NVIDIA CDI device nvidia.com/gpu=1):
#   voice-stt  Speaches (faster-whisper on CUDA; also Kokoro ONNX TTS)  :8771
#              volume voice-stt-hf  -> Hugging Face cache (models)
#   voice-tts  Kokoro-FastAPI (Kokoro-82M on PyTorch CUDA)               :8772
#              models are baked into the image
# GPU 0 belongs to the talker; nothing here touches it, nor any other service.
set -euo pipefail

HOST="${GPU_HOST:-gpu-server-002}"
GPU="${GPU_DEVICE:-nvidia.com/gpu=1}"
STT_PORT="${STT_PORT:-8771}"
TTS_PORT="${TTS_PORT:-8772}"
SPEACHES_IMAGE="${SPEACHES_IMAGE:-ghcr.io/speaches-ai/speaches:0.9.0-rc.3-cuda-12.6.3}"
KOKORO_IMAGE="${KOKORO_IMAGE:-ghcr.io/remsky/kokoro-fastapi-gpu:v0.9.0-cu128}"
# Speaches model ids (Hugging Face repos). large-v3-turbo is the default: on
# a 3090 it is ~2x faster than large-v3 at nearly the same English accuracy.
STT_MODEL="${STT_MODEL:-deepdml/faster-whisper-large-v3-turbo-ct2}"
STT_MODELS_EXTRA="${STT_MODELS_EXTRA:-Systran/faster-whisper-large-v3}"
SPEACHES_TTS_MODEL="${SPEACHES_TTS_MODEL:-speaches-ai/Kokoro-82M-v1.0-ONNX}"
# The host also runs CI builds (load ~45 on 24 cores); a higher CPU weight
# (default 1024) keeps request handling responsive. Affects only these containers.
CPU_SHARES="${CPU_SHARES:-8192}"

remote() { ssh -o ConnectTimeout=10 "$HOST" "$@"; }

health() {
  remote "curl -fsS -m 5 http://127.0.0.1:$STT_PORT/health >/dev/null 2>&1 && echo 'voice-stt: healthy' || echo 'voice-stt: not ready'
          curl -fsS -m 5 http://127.0.0.1:$TTS_PORT/health >/dev/null 2>&1 && echo 'voice-tts: healthy' || echo 'voice-tts: not ready'"
}

case "${1:-up}" in
status)
  remote "docker ps -a --filter name=voice-stt --filter name=voice-tts --format '{{.Names}}  {{.Image}}  {{.Status}}  {{.Ports}}'
          nvidia-smi --query-gpu=index,memory.used,memory.total,utilization.gpu --format=csv"
  health
  exit 0
  ;;
logs)
  remote "docker logs --tail 40 voice-stt 2>&1; echo ----; docker logs --tail 40 voice-tts 2>&1"
  exit 0
  ;;
down)
  remote "docker rm -f voice-stt voice-tts"
  exit 0
  ;;
up) ;;
*)
  echo "usage: $0 [up|status|logs|down]" >&2
  exit 2
  ;;
esac

echo "== Pulling images on $HOST"
remote "docker pull -q $SPEACHES_IMAGE && docker pull -q $KOKORO_IMAGE"

echo "== (Re)creating containers on $GPU"
remote bash -s <<EOF
set -euo pipefail
docker rm -f voice-stt voice-tts >/dev/null 2>&1 || true
docker volume create voice-stt-hf >/dev/null
# Speaches: models stay loaded (TTL -1), no Gradio UI, VAD filter off (the
# conductor sends whole utterances; OpenAI's API has no VAD filter either).
docker run -d --name voice-stt --restart unless-stopped \
  --device $GPU --cpu-shares $CPU_SHARES \
  -p 0.0.0.0:$STT_PORT:8000 \
  -v voice-stt-hf:/home/ubuntu/.cache/huggingface/hub \
  -e STT_MODEL_TTL=-1 -e TTS_MODEL_TTL=-1 \
  -e ENABLE_UI=false -e LOG_LEVEL=info \
  -e _UNSTABLE_VAD_FILTER=false \
  -e WHISPER__INFERENCE_DEVICE=cuda -e WHISPER__COMPUTE_TYPE=float16 \
  -e 'PRELOAD_MODELS=["$STT_MODEL","$STT_MODELS_EXTRA","$SPEACHES_TTS_MODEL"]' \
  $SPEACHES_IMAGE
docker run -d --name voice-tts --restart unless-stopped \
  --device $GPU --cpu-shares $CPU_SHARES \
  -p 0.0.0.0:$TTS_PORT:8880 \
  -e API_LOG_LEVEL=INFO \
  $KOKORO_IMAGE
EOF

echo "== Waiting for the services (first start downloads models)"
for _ in $(seq 120); do
  out=$(health)
  if ! grep -q 'not ready' <<<"$out"; then break; fi
  sleep 5
done
health

# Speaches downloads on PRELOAD_MODELS but loads into GPU memory on first
# use; one tiny request per model makes the first real request warm.
echo "== Warming the models"
remote bash -s <<EOF
set -e
head -c 32000 /dev/zero | (printf 'RIFF\x24\x7d\x00\x00WAVEfmt \x10\x00\x00\x00\x01\x00\x01\x00\x80\x3e\x00\x00\x00\x7d\x00\x00\x02\x00\x10\x00data\x00\x7d\x00\x00'; cat) >/tmp/voice-silence.wav
for m in $STT_MODEL $STT_MODELS_EXTRA; do
  curl -fsS -m 300 http://127.0.0.1:$STT_PORT/v1/audio/transcriptions -F file=@/tmp/voice-silence.wav -F model=\$m >/dev/null && echo "warm: \$m"
done
curl -fsS -m 300 http://127.0.0.1:$STT_PORT/v1/audio/speech -H 'Content-Type: application/json' \
  -d '{"model":"$SPEACHES_TTS_MODEL","voice":"af_heart","input":"Ready.","response_format":"pcm"}' -o /dev/null && echo "warm: speaches $SPEACHES_TTS_MODEL"
curl -fsS -m 300 http://127.0.0.1:$TTS_PORT/v1/audio/speech -H 'Content-Type: application/json' \
  -d '{"model":"kokoro","voice":"af_heart","input":"Ready.","response_format":"pcm"}' -o /dev/null && echo "warm: kokoro-fastapi"
EOF
remote "nvidia-smi --query-gpu=index,memory.used,memory.total --format=csv"
echo "STT: http://$HOST.home.arpa:$STT_PORT/v1   TTS: http://$HOST.home.arpa:$TTS_PORT/v1 (Speaches TTS also on :$STT_PORT)"
