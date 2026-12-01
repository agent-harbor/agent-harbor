# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# BgTTS-38M-V2 for the Bulgarian TTS bake-off, CPU only (no GPU device): the 2026-11-26 test's
# BgTts class (../bulgarian/tts.py) in that test's pinned venv (../bulgarian/requirements-tts.txt,
# torch's CPU build). It imports the earlier test's modules, so the build context is
# PoC/voice-mode; Dockerfile.dockerignore beside this file limits it to what the server reads:
#   cd PoC/voice-mode && DOCKER_BUILDKIT=1 docker build -f bg-tts-bakeoff/servers/bgtts/Dockerfile -t bakeoff-bgtts .
# Run with the pinned files (pins.json `local` paths under models/ and torch-home/) read-only, a
# writable work directory, the reference voice, and the call demo service's CPU limit:
#   docker run --rm --cpus 6 -v <work>/models:/work/models:ro -v <work>/torch-home:/work/torch-home:ro \
#     -v <ref dir>:/ref:ro -p <port>:8000 bakeoff-bgtts
FROM docker.io/library/python:3.13.13-slim-bookworm

ENV PIP_NO_CACHE_DIR=1
RUN apt-get update && apt-get install -y --no-install-recommends git libsndfile1 && rm -rf /var/lib/apt/lists/*
COPY bulgarian/requirements-tts.txt /voice/bulgarian/requirements-tts.txt
RUN pip install --extra-index-url https://download.pytorch.org/whl/cpu -r /voice/bulgarian/requirements-tts.txt
COPY bulgarian/tts.py bulgarian/fixture.py /voice/bulgarian/
COPY bulgarian/corpora/bg-fixture-manifest.json /voice/bulgarian/corpora/
COPY latency/corpus_manifest.py latency/vuc_t1_corpus.py latency/stt_prompt_bench.py latency/guard.py /voice/latency/
COPY conductor/screen.py /voice/conductor/
COPY bg-tts-bakeoff/pins.py bg-tts-bakeoff/pins.json /voice/bg-tts-bakeoff/
COPY bg-tts-bakeoff/servers/serving.py /voice/bg-tts-bakeoff/servers/
COPY bg-tts-bakeoff/servers/bgtts/server.py /voice/bg-tts-bakeoff/servers/bgtts/
RUN mkdir -p /work
EXPOSE 8000
ENTRYPOINT ["python", "/voice/bg-tts-bakeoff/servers/bgtts/server.py", "--work", "/work", \
            "--reference", "/ref/daria-reference.wav", "--port", "8000"]
