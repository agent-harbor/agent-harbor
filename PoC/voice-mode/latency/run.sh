#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Latency bench for the conductor (bench.py; README.md).
#   ./run.sh --list
#   ./run.sh --preset baseline --repeat 5
#   ./run.sh --preset all --repeat 3 --brain none
#   ./run.sh --summarize            rewrite summary.md from the saved runs
#   ./run.sh pytest [-k ...]        the bench's own tests (all of tests/: overlap guard, results check)
#   ./run.sh pytest tests/test_x.py only the given test files or node ids (relative to this directory)
#   ./run.sh first-audio --label L  first-audio sweep of the deployed talker (first_audio.py)
#   ./run.sh brain --repeat 3 ...   brain first-useful-event bench (brain_bench.py; starts its own brains)
#   ./run.sh stt-prompt --export S  STT word error rate with and without the on-screen identifiers as prompt
#   ./run.sh vuc-t1 --export S      VUC-T1: each surface context's prompt on the frozen corpus (vuc_t1_bench.py)
#   ./run.sh vuc-r3 --export S      VUC-R3: the answer parser on answers read through voice-stt (../readback/r3_bench.py)
#   ./run.sh context-limit --export S  the talker's context limit and its OOM cleanup (context_limit.py)
#   ./run.sh turn-end --stamp S ...  end-of-turn decision latency and false cut-offs (turn_bench.py)
#   ./run.sh browser --service S ... the utterances through a web voice mode in Chromium (browser_bench.py)
# Uses the conductor's environment: ../flake.nix (../dev-shell.sh), and the
# conductor's venv (~/.cache/agent-harbor/voice-poc/conductor/venv).
# Results: ~/.cache/agent-harbor/voice-poc/latency/results/ (--out DIR).
set -euo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
source "$HERE/../dev-shell.sh"
voice_poc_dev_shell "$HERE/.." "$0" "$@"
CACHE="${CONDUCTOR_CACHE:-$HOME/.cache/agent-harbor/voice-poc/conductor}"
export UV_PROJECT_ENVIRONMENT="$CACHE/venv" CONDUCTOR_CACHE="$CACHE" PYTHONUNBUFFERED=1
# A bench checkout on m1-mini keeps its caches (this venv, about 2.5 GB, and
# the results) under the checkout, in cache.noindex/ (README.md "m1-mini:
# everyday-use figures"). macOS's Spotlight skips a folder whose name ends in
# .noindex or starts with a dot (the default caches, under ~/.cache), but
# indexes any other folder; an empty .metadata_never_index inside a folder no
# longer stops it on current macOS
# (https://eclecticlight.co/2024/07/09/excluding-folders-and-files-from-time-machine-spotlight-and-icloud-drive/).
# So warn about a cache inside the checkout that no such folder covers.
if [[ "$(uname -s)" == Darwin ]]; then
  # The physical path of $1, which need not exist yet: its longest existing
  # ancestor resolved (symlinks, "..") and the rest appended as given.
  physical_path() {
    local p="$1" rest=""
    [[ "$p" == /* ]] || p="$PWD/$p"
    while [[ -n "$p" && ! -d "$p" ]]; do
      rest="/${p##*/}$rest"
      p="${p%/*}"
    done
    echo "$(cd "${p:-/}" && pwd -P)$rest"
  }
  root="$(cd "$HERE/../../.." && pwd -P)"
  unindexed='/(\.[^./][^/]*|[^/]*\.noindex)/'
  for c in "$CACHE" "${LATENCY_CACHE:-}"; do
    [[ -n "$c" ]] || continue
    c="$(physical_path "$c")"
    if [[ "$c/" == "$root/"* && ! "$c/" =~ $unindexed ]]; then
      echo "run.sh: warning: the cache $c is inside the checkout, where Spotlight indexes it;" \
        "keep the caches under $root/cache.noindex/ (README.md, \"m1-mini: everyday-use figures\")" >&2
    fi
  done
fi
(cd "$HERE/../conductor" && { uv sync --frozen --quiet 2>/dev/null || uv sync --quiet; })
if [[ "${1:-}" == pytest ]]; then
  shift
  cd "$HERE"
  # With no test path among the arguments (none, or only options such as
  # -q or -k EXPR), run all of tests/; with one or more (tests/test_x.py,
  # tests/test_x.py::test_y, relative to this directory), run only those.
  # An argument is a test path when it names an existing file or directory
  # once any ::node-id suffix is dropped.
  TESTS=("$HERE/tests")
  for a in "$@"; do
    if [[ "$a" != -* && -e "${a%%::*}" ]]; then
      TESTS=()
      break
    fi
  done
  exec "$CACHE/venv/bin/python" -m pytest -c "$HERE/tests/pytest.ini" ${TESTS[@]+"${TESTS[@]}"} "$@"
fi
if [[ "${1:-}" == brain ]]; then
  shift
  exec "$CACHE/venv/bin/python" "$HERE/brain_bench.py" "$@"
fi
if [[ "${1:-}" == stt-prompt ]]; then
  shift
  exec "$CACHE/venv/bin/python" "$HERE/stt_prompt_bench.py" "$@"
fi
if [[ "${1:-}" == vuc-t1 ]]; then
  shift
  exec "$CACHE/venv/bin/python" "$HERE/vuc_t1_bench.py" "$@"
fi
if [[ "${1:-}" == vuc-r3 ]]; then
  shift
  exec "$CACHE/venv/bin/python" "$HERE/../readback/r3_bench.py" "$@"
fi
if [[ "${1:-}" == context-limit ]]; then
  shift
  exec "$CACHE/venv/bin/python" "$HERE/context_limit.py" "$@"
fi
if [[ "${1:-}" == turn-end ]]; then
  shift
  exec "$CACHE/venv/bin/python" "$HERE/turn_bench.py" "$@"
fi
if [[ "${1:-}" == browser ]]; then
  shift
  exec "$CACHE/venv/bin/python" "$HERE/browser_bench.py" "$@"
fi
if [[ "${1:-}" == first-audio ]]; then
  shift
  exec "$CACHE/venv/bin/python" "$HERE/first_audio.py" "$@"
fi
exec "$CACHE/venv/bin/python" "$HERE/bench.py" "$@"
