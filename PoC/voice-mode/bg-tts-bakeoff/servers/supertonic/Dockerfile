# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Supertonic 3 for the Bulgarian TTS bake-off, CPU only (no GPU device): the supertonic SDK and
# ONNX Runtime, as the card installs it (pip install supertonic). Build from the bake-off directory:
#   docker build -f servers/supertonic/Dockerfile -t bakeoff-supertonic .
# Run beside the call demo's Bulgarian TTS service, with the same CPU limit it has:
#   docker run --rm --cpus 6 -v <models>:/models:ro -p <port>:8000 bakeoff-supertonic
FROM docker.io/library/python:3.12.12-slim-bookworm

ENV PIP_NO_CACHE_DIR=1
RUN apt-get update && apt-get install -y --no-install-recommends libsndfile1 && rm -rf /var/lib/apt/lists/*
COPY servers/supertonic/requirements.txt /bakeoff/servers/supertonic/requirements.txt
RUN pip install -r /bakeoff/servers/supertonic/requirements.txt && pip freeze > /installed.lock
COPY pins.py pins.json /bakeoff/
COPY servers/serving.py /bakeoff/servers/serving.py
COPY servers/supertonic/server.py /bakeoff/servers/supertonic/server.py
EXPOSE 8000
# 4 ONNX Runtime threads, as BgTTS and the 2026-11-26 test use: left unset, ONNX Runtime starts one
# thread per host core inside a 6-CPU container and is throttled.
ENTRYPOINT ["python", "/bakeoff/servers/supertonic/server.py", "--models", "/models", "--port", "8000", "--threads", "4"]
