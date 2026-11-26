#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Build and (re)start the talker container on gpu-server-002 (GPU 0 only;
# GPU 1 belongs to the STT/TTS services).
#
#   gpu/deploy.sh            copy sources, build the image, restart the container
#   gpu/deploy.sh logs       follow the container's log
#   gpu/deploy.sh stop       stop and remove the container
#   gpu/deploy.sh status     container state + GPU memory
#   gpu/deploy.sh download   fetch the model weights into ~/voice-poc/hf on the host
#
# CPU weight: the model's token loop runs on the CPU, so under the host's CI load the talker
# needs the same weight as voice-stt and voice-tts (--cpu-shares 8192); nice only ranks
# threads within the container. Without it the talker fell to about 0.5x real time
# (VUC, 2026-11-26).
#
# Environment: TALKER_HOST (ssh host, default gpu-server-002), TALKER_PORT
# (default 8770), TALKER_GPU (default 0), and the model settings
# TALKER_PROFILE=1, TALKER_TTS_FP16=0|1, TALKER_FLOW_STEPS=N, TALKER_TTS_CHUNK=N,
# TALKER_FIRST_CHUNK=N, TALKER_WAV_CHUNK=N, TALKER_TRIM_RMS / TALKER_TRIM_LOOKBACK / TALKER_TRIM_MAX
# (leading-silence trim), TALKER_FIRST_DELTA_MIN (least audio in the first delta after the
# trim; default first_chunk_secs), TALKER_NICE, TALKER_PREFILL (../README.md). The
# deployed settings and start time are in GET /health.
set -euo pipefail
here="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
host="${TALKER_HOST:-gpu-server-002}"
port="${TALKER_PORT:-8770}"
gpu="${TALKER_GPU:-0}"
name=voice-talker
image=voice-talker:latest
remote_dir='~/voice-poc/talker-src'
# Model settings passed through to the container when set (see minicpm.py).
envs=""
for v in TALKER_PROFILE TALKER_TTS_FP16 TALKER_FLOW_STEPS TALKER_TTS_CHUNK TALKER_FIRST_CHUNK TALKER_WAV_CHUNK TALKER_TORCH_THREADS \
  TALKER_PREFILL TALKER_TRIM_RMS TALKER_TRIM_LOOKBACK TALKER_TRIM_MAX TALKER_FIRST_DELTA_MIN; do
  [[ -n "${!v:-}" ]] && envs+=" -e $v=${!v}"
done

case "${1:-deploy}" in
logs) exec ssh "$host" docker logs -f --tail 100 "$name" ;;
stop) exec ssh "$host" "docker rm -f $name" ;;
status)
  exec ssh "$host" "docker ps -a --filter name=$name --format '{{.Names}} {{.Status}} {{.Ports}}'; nvidia-smi --query-gpu=index,memory.used,memory.total --format=csv"
  ;;
download)
  # Runs in a throwaway container so nothing is installed on the host.
  exec ssh "$host" "mkdir -p ~/voice-poc/hf && docker run --rm -v \$HOME/voice-poc/hf:/hf -e HF_HOME=/hf python:3.12-slim \
    sh -c 'pip install -q huggingface_hub hf_transfer && HF_HUB_ENABLE_HF_TRANSFER=1 hf download openbmb/MiniCPM-o-4_5 --revision d59117d19ddb8a28a62f1b5f4e3b34ac48d510a4 --exclude \"*.mp4\"'"
  ;;
deploy) ;;
*)
  echo "usage: $0 [deploy|logs|stop|status|download]" >&2
  exit 2
  ;;
esac

ssh "$host" "mkdir -p $remote_dir/gpu ~/voice-poc/hf"
scp -q "$here/server.py" "$here/onset.py" "$here/minicpm.py" "$host:$remote_dir/"
scp -q "$here/gpu/Dockerfile" "$here/gpu/requirements.txt" "$host:$remote_dir/gpu/"
ssh "$host" "cd $remote_dir && docker build -q -f gpu/Dockerfile -t $image . && \
  (docker rm -f $name >/dev/null 2>&1 || true) && \
  docker run -d --name $name --restart unless-stopped \
    --device nvidia.com/gpu=$gpu --cap-add SYS_NICE -e TALKER_NICE=${TALKER_NICE:--20}$envs \
    --cpu-shares 8192 \
    -v \$HOME/voice-poc/hf:/hf \
    -p 0.0.0.0:$port:8770 \
    $image"
echo "started $name on $host:$port; waiting for the model to load ..."
for _ in $(seq 120); do
  if ssh "$host" "docker logs $name 2>&1 | grep -q 'listening on'"; then
    ssh "$host" "docker logs --tail 5 $name 2>&1"
    echo "ready: ws://$host.home.arpa:$port/v1/realtime"
    exit 0
  fi
  if ! ssh "$host" "docker ps -q --filter name=$name --filter status=running | grep -q ."; then
    ssh "$host" "docker logs --tail 40 $name 2>&1"
    echo "container exited" >&2
    exit 1
  fi
  sleep 5
done
echo "still loading; check: $0 logs" >&2
exit 1
