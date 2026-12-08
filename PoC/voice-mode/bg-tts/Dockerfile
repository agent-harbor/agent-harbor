# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# The Bulgarian TTS service (server.py) for gpu-server-002, CPU only: the container gets
# no GPU device (deploy.sh). The pinned model files are fetched into the host's
# ~/voice-poc/bg-tts-models (deploy.sh download) and mounted read-only at /models; the
# service verifies every sha256 before it loads anything (pins.py).
#
# Two venvs, so the GPL boundary is physical: /opt/piper holds piper-tts (GPL-3.0),
# whose `piper` program the service runs as a child process; /opt/svc holds the
# service, which cannot import piper at all.
FROM python:3.12-slim

ENV DEBIAN_FRONTEND=noninteractive PIP_NO_CACHE_DIR=1 PYTHONUNBUFFERED=1 \
    HF_HUB_OFFLINE=1 HF_HUB_DISABLE_TELEMETRY=1 TORCH_FORCE_WEIGHTS_ONLY_LOAD=1 \
    PIPER_BIN=/opt/piper/bin/piper BG_TTS_THREADS=4
RUN apt-get update && apt-get install -y --no-install-recommends libsndfile1 curl \
    && rm -rf /var/lib/apt/lists/*
COPY requirements-piper.txt requirements.txt /tmp/
RUN python -m venv /opt/piper && /opt/piper/bin/pip install -r /tmp/requirements-piper.txt
RUN python -m venv /opt/svc && /opt/svc/bin/pip install --index-url https://download.pytorch.org/whl/cpu \
      torch==2.9.1 torchaudio==2.9.1 \
    && /opt/svc/bin/pip install -r /tmp/requirements.txt
RUN useradd --create-home --uid 10001 tts
WORKDIR /app
COPY server.py piper_proc.py bgtts_engine.py safe_load.py pins.py resample.py /app/
USER tts
EXPOSE 8773
HEALTHCHECK --interval=30s --timeout=5s --start-period=120s CMD curl -fsS http://127.0.0.1:8773/health || exit 1
ENTRYPOINT ["/opt/svc/bin/python", "server.py", "--host", "0.0.0.0", "--port", "8773", "--models", "/models", \
            "--work-dir", "/tmp/piper-out"]
