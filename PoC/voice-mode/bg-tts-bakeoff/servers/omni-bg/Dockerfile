# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# OmniVoice-BG for the Bulgarian TTS bake-off: the omnivoice package only, with the torch build
# the base card names (torch 2.8.0+cu128). Build from the bake-off directory:
#   docker build -f servers/omni-bg/Dockerfile -t bakeoff-omni-bg .
# Run with the pinned weights and the reference voice mounted read-only and one GPU:
#   docker run --rm --gpus device=N -v <models>:/models:ro -v <ref dir>:/ref:ro -p <port>:8000 bakeoff-omni-bg
FROM docker.io/nvidia/cuda:12.8.1-runtime-ubuntu24.04

ENV DEBIAN_FRONTEND=noninteractive PIP_NO_CACHE_DIR=1
RUN apt-get update && apt-get install -y --no-install-recommends python3 python3-venv libsndfile1 ffmpeg \
    && rm -rf /var/lib/apt/lists/* && python3 -m venv /opt/venv
ENV PATH=/opt/venv/bin:$PATH
COPY servers/omni-bg/requirements.txt /bakeoff/servers/omni-bg/requirements.txt
RUN pip install --extra-index-url https://download.pytorch.org/whl/cu128 -r /bakeoff/servers/omni-bg/requirements.txt \
    && pip freeze > /opt/venv/installed.lock
COPY pins.py pins.json /bakeoff/
COPY servers/serving.py /bakeoff/servers/serving.py
COPY servers/omni-bg/server.py /bakeoff/servers/omni-bg/server.py
# A GPU memory cap for every Python process, when BAKEOFF_GPU_MEM_CAP_GB is set (memcap/sitecustomize.py).
COPY servers/memcap/sitecustomize.py /bakeoff/memcap/sitecustomize.py
ENV PYTHONPATH=/bakeoff/memcap
EXPOSE 8000
ENTRYPOINT ["python", "/bakeoff/servers/omni-bg/server.py", "--models", "/models", \
            "--ref-audio", "/ref/daria-reference.wav", "--ref-text-file", "/ref/daria-reference.txt", "--port", "8000"]
