#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Guided recording session for the wake-name / voice-ID measurements.
#
#   ./record.sh                         record yourself (prompts for "Harbor")
#   ./record.sh --name Jarvis           a different wake name
#   ./record.sh --speaker guest --sections impostor --session <same session>
#                                       add a second person (impostor set)
#   ./record.sh --list-devices | --device N
#   ./record.sh --fake-voice Samantha --auto --out DIR
#                                       no microphone: feeds `say -o` WAVs
#                                       through the same capture logic
#   ./record.sh --help                  all options
#
# Recordings: ~/.cache/agent-harbor/voice-poc/recordings/<session>/
set -euo pipefail
# ./flake.nix (uv, Python 3.11, PortAudio), entered through ../dev-shell.sh.
source "$(dirname "${BASH_SOURCE[0]}")/../dev-shell.sh"
voice_poc_dev_shell "$(dirname "${BASH_SOURCE[0]}")" "$0" "$@"
source "$(dirname "${BASH_SOURCE[0]}")/env.sh"
exec "$PY" "$HERE/record.py" "$@"
