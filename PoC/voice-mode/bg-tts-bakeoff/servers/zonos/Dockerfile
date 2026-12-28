# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# ZONOS3-Mini for the Bulgarian TTS bake-off: Zyphra's own CUDA server only.
# Build from the bake-off directory (its pins.json and pins.py go in):
#   docker build -f servers/zonos/Dockerfile -t bakeoff-zonos .
# Run with the pinned weights mounted read-only and one GPU:
#   docker run --rm --gpus device=N -v <models>:/models:ro -p <port>:1919 bakeoff-zonos
# The stack is pinned by the repository commit and its own uv.lock (`uv sync --locked`);
# CUDA 12.8 is the toolkit its README names. libnuma1: sgl_kernel's common_ops library links
# libnuma.so.1 and refuses to load without it (found in the first development window). python3-dev:
# Triton compiles a small CUDA helper against Python.h while the server captures CUDA graphs (second window).
FROM docker.io/nvidia/cuda:12.8.1-devel-ubuntu24.04

ARG ZONOS3_COMMIT=a50e14117d99181ba7f28047b451ba03ba1a09a9
ENV DEBIAN_FRONTEND=noninteractive CUDA_HOME=/usr/local/cuda-12.8 ZONOS3_DIR=/opt/zonos3 \
    UV_LINK_MODE=copy HF_HOME=/hf
RUN apt-get update && apt-get install -y --no-install-recommends git ca-certificates python3 python3-pip python3-dev libnuma1 \
    && rm -rf /var/lib/apt/lists/*
COPY servers/zonos/requirements.txt /bakeoff/servers/zonos/requirements.txt
RUN pip3 install --no-cache-dir --break-system-packages -r /bakeoff/servers/zonos/requirements.txt
RUN git clone https://github.com/Zyphra/ZONOS3-Mini.git /opt/zonos3 \
    && cd /opt/zonos3 && git checkout --detach "$ZONOS3_COMMIT" \
    && test "$(git rev-parse HEAD)" = "$ZONOS3_COMMIT" \
    && git submodule update --init --recursive \
    && uv sync --locked --all-packages --group phonemize
COPY pins.py pins.json /bakeoff/
COPY servers/serving.py /bakeoff/servers/serving.py
COPY servers/zonos/server.py /bakeoff/servers/zonos/server.py
# A GPU memory cap for every Python process, when BAKEOFF_GPU_MEM_CAP_GB is set (memcap/sitecustomize.py).
COPY servers/memcap/sitecustomize.py /bakeoff/memcap/sitecustomize.py
ENV PYTHONPATH=/bakeoff/memcap
EXPOSE 1919
ENTRYPOINT ["python3", "/bakeoff/servers/zonos/server.py", "--models", "/models", "--port", "1919"]
