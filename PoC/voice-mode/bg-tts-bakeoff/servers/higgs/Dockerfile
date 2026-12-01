# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Higgs TTS 3 (4B) for the Bulgarian TTS bake-off: SGLang-Omni only, as the model card installs it
# (AGENTS.md Path B: the lmsysorg/sglang-omni image, then `uv pip install -e .` of the repository).
# The base image must be pinned by digest (the card names only the moving `:dev` tag):
#   docker pull lmsysorg/sglang-omni:dev && docker inspect --format '{{index .RepoDigests 0}}' lmsysorg/sglang-omni:dev
#   docker build -f servers/higgs/Dockerfile --build-arg BASE=lmsysorg/sglang-omni@sha256:<digest> -t bakeoff-higgs .
# Run with the pinned weights mounted read-only and one GPU:
#   docker run --rm --gpus device=N --shm-size 32g --ipc host -v <models>:/models:ro -p <port>:8000 bakeoff-higgs
ARG BASE=unpinned
FROM ${BASE}
ARG BASE
ARG SGLANG_OMNI_COMMIT=aec761200b89ab3335aaf89e126fbfb105909f5c
RUN case "$BASE" in *@sha256:*) ;; *) echo "BASE must name the image by digest" >&2; exit 1;; esac
ENV HF_HOME=/hf UV_LINK_MODE=copy
COPY servers/higgs/requirements.txt /bakeoff/servers/higgs/requirements.txt
RUN python3 -m pip install --no-cache-dir -r /bakeoff/servers/higgs/requirements.txt
RUN git clone https://github.com/sgl-project/sglang-omni.git /opt/sglang-omni \
    && cd /opt/sglang-omni && git checkout --detach "$SGLANG_OMNI_COMMIT" \
    && test "$(git rev-parse HEAD)" = "$SGLANG_OMNI_COMMIT" \
    && uv venv .venv -p 3.12 && . .venv/bin/activate && uv pip install -e . \
    && uv pip freeze > /opt/sglang-omni/installed.lock
ENV PATH=/opt/sglang-omni/.venv/bin:$PATH
COPY pins.py pins.json /bakeoff/
COPY servers/serving.py /bakeoff/servers/serving.py
COPY servers/higgs/server.py /bakeoff/servers/higgs/server.py
# A GPU memory cap for every Python process, when BAKEOFF_GPU_MEM_CAP_GB is set (memcap/sitecustomize.py).
COPY servers/memcap/sitecustomize.py /bakeoff/memcap/sitecustomize.py
ENV PYTHONPATH=/bakeoff/memcap
EXPOSE 8000
ENTRYPOINT ["python3", "/bakeoff/servers/higgs/server.py", "--models", "/models", "--port", "8000"]
