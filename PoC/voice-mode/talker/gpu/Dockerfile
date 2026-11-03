# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Talker (MiniCPM-o 4.5 by default) for gpu-server-002. Built and started by
# deploy.sh; models live in the host's ~/voice-poc/hf, mounted at /hf.
FROM pytorch/pytorch:2.8.0-cuda12.8-cudnn9-runtime

ENV DEBIAN_FRONTEND=noninteractive PIP_NO_CACHE_DIR=1 PYTHONUNBUFFERED=1 \
    HF_HOME=/hf HF_HUB_DISABLE_TELEMETRY=1 HF_HUB_OFFLINE=1
RUN apt-get update && apt-get install -y --no-install-recommends ffmpeg libsndfile1 \
    && rm -rf /var/lib/apt/lists/*
COPY gpu/requirements.txt /tmp/requirements.txt
RUN pip install -r /tmp/requirements.txt
WORKDIR /app
COPY server.py onset.py minicpm.py /app/
EXPOSE 8770
ENTRYPOINT ["python", "server.py", "--host", "0.0.0.0", "--port", "8770"]
CMD ["--backend", "minicpm"]
