#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# runquota-bridge.sh VERB [FLAGS...] -- COMMAND [ARGS...]
#
# Runs COMMAND under a RunQuota lease when this host has RunQuota, and runs it
# unchanged when it does not. VERB is `run` (the command gets its width as
# RUNQUOTA_RUN_WIDTH, or as a flag an adapter writes into its command line:
# Playwright `--workers`, nextest `-j`, ...) or `jobserver` (cargo, make and
# ninja get a GNU make jobserver whose tokens are the lease's slots). FLAGS
# are that verb's own (`--width MIN:PREF`, `--mem SIZE`, `--stats-key KEY`).
# The exit status is COMMAND's.
#
# This is the wrapper-script form of the Justfile idiom in reprobuild's
# docs/user-guide/runquota-in-justfiles.md: the Justfile's shell enters the
# dev environment (scripts/nix-env.sh), and `just` evaluates every variable
# before it runs a recipe, so a backtick probe in the variable would enter the
# dev shell on every `just` invocation, `just --list` included. The variables
# `rqj` and `rq-webui` in the Justfile name this script instead, and
# scripts/run-test-suite.sh calls it for its lease.
#
# Decisions it keeps from the idiom:
#
#   * Probe for the VERB, not the binary. A `runquota` that predates a verb
#     does not reject the word: it prints its usage and exits 0, so a bridged
#     command would "pass" without having run. `run` is probed with
#     `runquota run --adapter list` (its first line is `adapters`), `jobserver`
#     by running it with no command (`runquota jobserver: missing command`,
#     which takes no lease). The two verbs landed separately; one says
#     nothing about the other.
#   * The fallback is the command itself: no RunQuota (or an old one) means
#     `exec COMMAND`. Where the verb exists but no daemon answers, `runquota`
#     itself runs the command without a lease (or refuses, under
#     RUNQUOTA_STRICT=1, which is the operator's choice).
#   * The operator's override is RQ: unset is auto; set and empty (`RQ=`)
#     turns the bridge off. In the Justfile a non-empty RQ replaces the whole
#     prefix (`rqj`, `rq-webui`), so this script never sees it; called
#     directly, a non-empty RQ is the same as unset.
#
# One bridge per command chain: a `run` started inside a `jobserver` (or the
# other way round) asks the host's ledger again and can queue behind its own
# parent, so put this at the top of a chain, not at each level.

set -euo pipefail

usage() {
  echo "usage: $0 run|jobserver [FLAGS...] -- COMMAND [ARGS...]" >&2
  exit 2
}

[[ $# -ge 1 ]] || usage
verb="$1"
shift
case "$verb" in
run | jobserver) ;;
*) usage ;;
esac

flags=()
while [[ $# -gt 0 && "$1" != "--" ]]; do
  flags+=("$1")
  shift
done
[[ $# -gt 0 ]] || usage # no `--`
shift
[[ $# -gt 0 ]] || usage # no command

# Whether the `runquota` on PATH has $verb. Never takes a lease.
bridge_verb_available() {
  command -v runquota >/dev/null 2>&1 || return 1
  local said
  case "$verb" in
  run)
    said="$(runquota run --adapter list 2>/dev/null || true)"
    [[ "$said" == adapters* ]]
    ;;
  jobserver)
    said="$(runquota jobserver 2>&1 || true)"
    [[ "$said" == *"runquota jobserver: missing command"* ]]
    ;;
  esac
}

if [[ -n "${RQ+set}" && -z "$RQ" ]]; then
  exec "$@"
fi
if ! bridge_verb_available; then
  exec "$@"
fi
exec runquota "$verb" ${flags[@]+"${flags[@]}"} -- "$@"
