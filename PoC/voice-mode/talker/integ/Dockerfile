# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# The TTS decode integration study only (prereg.json "image"): the deployed
# talker image, a C toolchain (TorchInductor and Triton compile with it), and
# the study's own files. The talker keeps its own image; ../minicpm.py is not
# changed. Built on gpu-server-002 by the driver from a directory holding
# this Dockerfile, integ_decode.py, prerun_check.py and prereg.json
# (README.md, "Running it"). Exactly two layers over the base: prerun_check.py
# checks that, and every file's sha256, inside the built image.
FROM voice-talker:latest
RUN apt-get update && apt-get install -y --no-install-recommends build-essential && rm -rf /var/lib/apt/lists/*
COPY integ_decode.py prerun_check.py prereg.json /integ/
ENTRYPOINT ["python", "/integ/integ_decode.py"]
