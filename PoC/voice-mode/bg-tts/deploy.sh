#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Deploy the Bulgarian TTS service (server.py) to gpu-server-002 as its own container,
# CPU only (no GPU device; the talker on GPU 0 and voice-stt/voice-tts on GPU 1 are
# untouched). The voice-campaign driver runs this, not a track agent.
#
#   ./deploy.sh download   fetch the pinned model files into ~/voice-poc/bg-tts-models on the
#                          host (a throwaway container runs pins.py; every sha256 is checked)
#   ./deploy.sh            copy the sources, build the image, (re)start the container, wait, warm
#   ./deploy.sh status     the container and its health
#   ./deploy.sh logs       follow its log
#   ./deploy.sh stop       stop and remove the container (the models stay)
#
# Environment: BG_TTS_HOST (ssh host, default gpu-server-002), BG_TTS_PORT (8773),
# BG_TTS_CPUS (CPU limit, default 6), BG_TTS_THREADS (torch threads for BgTTS, 4),
# BG_TTS_ONLY=piper-bg to serve Piper alone (no torch model loaded).
set -euo pipefail
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
host="${BG_TTS_HOST:-gpu-server-002}"
port="${BG_TTS_PORT:-8773}"
cpus="${BG_TTS_CPUS:-6}"
threads="${BG_TTS_THREADS:-4}"
name=voice-tts-bg
image=voice-tts-bg:latest
remote_dir='~/voice-poc/bg-tts-src'
models='$HOME/voice-poc/bg-tts-models'
only=""
[[ -n "${BG_TTS_ONLY:-}" ]] && only="--only $BG_TTS_ONLY"

remote() { ssh -o ConnectTimeout=10 "$host" "$@"; }
health() { remote "curl -fsS -m 5 http://127.0.0.1:$port/health" 2>/dev/null; }

case "${1:-deploy}" in
logs) exec ssh "$host" docker logs -f --tail 100 "$name" ;;
stop) exec ssh "$host" "docker rm -f $name" ;;
status)
  remote "docker ps -a --filter name=$name --format '{{.Names}}  {{.Image}}  {{.Status}}  {{.Ports}}'"
  health || echo "$name: not answering"
  echo
  exit 0
  ;;
download)
  remote "mkdir -p $remote_dir $models"
  scp -q "$here/pins.py" "$host:$remote_dir/"
  # pins.py is standard library only; the container sees nothing of the host but these two directories.
  exec ssh "$host" "docker run --rm -v \$HOME/voice-poc/bg-tts-src:/src:ro -v $models:/models python:3.12-slim \
    python /src/pins.py fetch --root /models && echo 'models: every pinned sha256 matches'"
  ;;
deploy) ;;
*)
  echo "usage: $0 [deploy|download|status|logs|stop]" >&2
  exit 2
  ;;
esac

if ! remote "docker run --rm -v \$HOME/voice-poc/bg-tts-src:/src:ro -v $models:/models:ro python:3.12-slim \
    python /src/pins.py verify --root /models" >/dev/null 2>&1; then
  echo "the pinned model files are not all on $host: run '$0 download' first" >&2
  exit 1
fi

echo "== Copying sources and building $image on $host"
remote "mkdir -p $remote_dir"
scp -q "$here/Dockerfile" "$here/requirements.txt" "$here/requirements-piper.txt" "$here/server.py" \
  "$here/piper_proc.py" "$here/bgtts_engine.py" "$here/safe_load.py" "$here/pins.py" "$here/resample.py" \
  "$host:$remote_dir/"
remote "cd $remote_dir && docker build -q -t $image ."

echo "== (Re)starting $name: CPU only, $cpus CPUs, port $port"
# No --device: this container sees no GPU. Models are read-only.
remote "(docker rm -f $name >/dev/null 2>&1 || true) && \
  docker run -d --name $name --restart unless-stopped \
    --cpus $cpus -e BG_TTS_THREADS=$threads \
    -v $models:/models:ro \
    -p 0.0.0.0:$port:8773 \
    $image $only"

echo "== Waiting for the models to load"
for _ in $(seq 60); do
  if health | grep -q '"healthy"'; then break; fi
  if ! remote "docker ps -q --filter name=$name --filter status=running | grep -q ."; then
    remote "docker logs --tail 40 $name 2>&1"
    echo "container exited" >&2
    exit 1
  fi
  sleep 5
done
health || {
  echo "not healthy yet; check: $0 logs" >&2
  exit 1
}
echo
warm_models="piper-bg bgtts"
[[ "${BG_TTS_ONLY:-}" == piper-bg ]] && warm_models="piper-bg"
for m in $warm_models; do
  remote "curl -fsS -m 120 http://127.0.0.1:$port/v1/audio/speech -H 'Content-Type: application/json' \
    -d '{\"model\":\"$m\",\"voice\":\"dimitar\",\"input\":\"Готов.\",\"response_format\":\"pcm\"}' -o /dev/null" &&
    echo "warm: $m"
done
echo "ready: http://$host.home.arpa:$port/v1 (../call-demo/talkers-bg.json names it)"
