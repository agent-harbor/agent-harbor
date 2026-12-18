#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
# cspell:words almalinux rockylinux archlinux opensuse gentoo
#
# The install script on real distributions (IS-M2,
# milestones/2026-11-19-Install-Script-and-Nix-Route). It replaces
# tests/nix-install-test/docker-test.sh, which tested the retired Nix route.
#
# Each distribution is a container of its official image. This branch's
# bundle (scripts/bundle-install-script.sh) is piped into the container's own
# `sh`, exactly as users run `curl -fsSL https://install.agent-harbor.com | sh`,
# with `--yes`, against the production repositories. It installs agent-harbor,
# the one package the script installs (BPP-M2p retired --variant; before, the
# test installed the small agent-harbor-fs alone).
# The outcome is compared with the one EXPECTATIONS lists for the
# distribution: installed (the installer's own verification ran), refused
# (stopped before any change, naming the routes that exist), or a known
# failure (a defect owned by a later milestone; the row names the message, so
# a fix shows up here as an unexpected pass and the row must be updated).
#
# --dry-run runs the same bundle with --dry-run: it changes nothing, even in
# the container, and checks the route and the plan each distribution gets.
#
# Usage:
#   distro-test.sh matrix [all | IMAGE[,IMAGE...]]   JSON matrix for GitHub Actions
#   distro-test.sh list                              the distributions and outcomes
#   distro-test.sh run [--dry-run] [--bundle FILE] [all | IMAGE...]
#
# Environment: AH_TEST_LOG_DIR (default .result/test-logs) for the per-run
# logs; DISTRO_TEST_TIMEOUT (seconds, default 1800) per container.
#
# Needs docker. It starts only containers it names (ah-distro-test-<pid>-<n>)
# and removes only those.

set -uo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"

# IMAGE|OUTCOME|REAL-RUN MATCH|DRY-RUN MATCH
#   OUTCOME: installed (exit 0), refused (exit 1) or fails (exit 1).
#   REAL-RUN MATCH: text the real run's output must contain.
#   DRY-RUN MATCH: text the --dry-run output must contain (exit 0 unless the
#   outcome is refused).
# Known failures (production):
#   - alpine (as of 2026-12-11): the bundle pins no Alpine repository key until
#     the production RSA key is minted and copied into packaging/keys/apk/, so
#     the APK route refuses before any change (specs/Packaging.md § "Signed
#     Arch and Alpine repositories").
#   - archlinux (as of 2026-12-11): the published Arch repository is unsigned
#     and serves no agent-harbor-archive-keyring.asc, which the installer now
#     requires; the first release that signs it makes this row installed again.
# alpine has no bash: --dry-run stops at the `apk add bash` it would run first.
# Debian 11 is not listed: its LTS ended 2026-08-31, and Debian's security pool no
# longer serves the packages its index names (operator decision, Zahary Karadjov,
# 2026-12-10).
installed="Verified: agentharborfs-fuse --help"
plan="agent-harbor tmux"
routes="Nothing was installed. Agent Harbor is also available as:"
EXPECTATIONS=(
  "ubuntu:24.04|installed|${installed}|${plan}"
  "ubuntu:22.04|installed|${installed}|${plan}"
  "debian:12|installed|${installed}|${plan}"
  "fedora:41|installed|${installed}|${plan}"
  "rockylinux:9|installed|${installed}|${plan}"
  "almalinux:9|installed|${installed}|${plan}"
  "quay.io/centos/centos:stream9|installed|${installed}|${plan}"
  "archlinux:latest|fails|Could not download the repository keyring https://arch.agent-harbor.com/agent-harbor-archive-keyring.asc|${plan}"
  "alpine:3.20|fails|pins no Alpine repository key|apk add bash"
  "opensuse/leap:15.6|refused|${routes}|${routes}"
  "gentoo/stage3:latest|refused|${routes}|${routes}"
)

die() {
  printf 'distro-test: %s\n' "$*" >&2
  exit 2
}

# expectation IMAGE: the EXPECTATIONS row of IMAGE, or nothing.
expectation() {
  local row
  for row in "${EXPECTATIONS[@]}"; do
    if [[ "${row%%|*}" == "$1" ]]; then
      printf '%s\n' "$row"
      return 0
    fi
  done
  return 1
}

# images ARG...: the images ARG names (all, IMAGE, or IMAGE,IMAGE), one per
# line; an image without an EXPECTATIONS row is an error.
images() {
  local arg image row
  if [[ $# -eq 0 ]]; then set -- all; fi
  for arg in "$@"; do
    if [[ "$arg" == "all" ]]; then
      for row in "${EXPECTATIONS[@]}"; do printf '%s\n' "${row%%|*}"; done
      continue
    fi
    for image in ${arg//,/ }; do
      expectation "$image" >/dev/null || die "no expected outcome for ${image}; add it to EXPECTATIONS"
      printf '%s\n' "$image"
    done
  done
}

# safe_name IMAGE: IMAGE usable in artifact and container names.
safe_name() {
  printf '%s' "$1" | tr ':/.' '---'
}

cmd_matrix() {
  local image first=1 list
  list="$(images "$@")" || exit 2
  printf '{"include":['
  while IFS= read -r image; do
    [[ $first -eq 1 ]] || printf ','
    first=0
    printf '{"distro":"%s","safe_name":"%s"}' "$image" "$(safe_name "$image")"
  done <<<"$list"
  printf ']}\n'
}

cmd_list() {
  local row image outcome
  for row in "${EXPECTATIONS[@]}"; do
    IFS='|' read -r image outcome _ <<<"$row"
    printf '%-32s %s\n' "$image" "$outcome"
  done
}

# Containers this run started, removed on exit (each also has --rm), and the
# scratch directory of the bundle.
started=()
work=""
cleanup() {
  local name
  for name in "${started[@]}"; do
    docker rm -f "$name" >/dev/null 2>&1 || true
  done
}

# run_one IMAGE MODE BUNDLE LOG: run the bundle in IMAGE; returns 0 when the
# outcome is the expected one.
run_one() {
  local image="$1" mode="$2" bundle="$3" log="$4" row outcome real_match dry_match
  local want_rc want_text name out rc
  row="$(expectation "$image")"
  IFS='|' read -r _ outcome real_match dry_match <<<"$row"
  local args=(--yes)
  if [[ "$mode" == "dry-run" ]]; then
    args+=(--dry-run)
    want_text="$dry_match"
    want_rc=0
    [[ "$outcome" == "refused" ]] && want_rc=1
  else
    want_text="$real_match"
    want_rc=1
    [[ "$outcome" == "installed" ]] && want_rc=0
  fi
  name="ah-distro-test-$$-${#started[@]}"
  started+=("$name")
  printf '=== %s (%s): expect exit %s and "%s"\n' "$image" "$mode" "$want_rc" "$want_text" | tee -a "$log"
  out="$(timeout "${DISTRO_TEST_TIMEOUT:-1800}" docker run --rm -i --name "$name" \
    --entrypoint sh "$image" -s -- "${args[@]}" <"$bundle" 2>&1)"
  rc=$?
  printf '%s\n--- exit %s\n' "$out" "$rc" >>"$log"
  if [[ "$rc" -eq "$want_rc" && "$out" == *"$want_text"* ]]; then
    printf 'ok   %s (%s): exit %s\n' "$image" "$mode" "$rc" | tee -a "$log"
    return 0
  fi
  printf 'FAIL %s (%s): exit %s, want %s with "%s"; last lines:\n' "$image" "$mode" "$rc" "$want_rc" "$want_text" | tee -a "$log" >&2
  printf '%s\n' "$out" | tail -n 15 | sed 's/^/  | /' >&2
  return 1
}

cmd_run() {
  local mode="install" bundle="" list image failures=0 log log_dir
  while [[ $# -gt 0 ]]; do
    case "$1" in
    --dry-run) mode="dry-run" ;;
    --bundle)
      [[ -n "${2:-}" ]] || die "--bundle needs a file"
      bundle="$2"
      shift
      ;;
    -*) die "unknown option: $1" ;;
    *) break ;;
    esac
    shift
  done
  list="$(images "$@")" || exit 2
  command -v docker >/dev/null 2>&1 || die "docker is not on PATH"
  log_dir="${AH_TEST_LOG_DIR:-${root}/.result/test-logs}"
  mkdir -p "$log_dir"
  log="$(mktemp "${log_dir}/install-script-distro.XXXXXX.log")"
  work="$(mktemp -d)"
  trap 'cleanup; [[ -z "$work" ]] || rm -rf "${work:?}"' EXIT
  trap 'exit 130' INT TERM
  if [[ -z "$bundle" ]]; then
    if ! "${root}/scripts/bundle-install-script.sh" "$work" >>"$log" 2>&1; then
      die "bundle-install-script.sh failed (log: ${log})"
    fi
    bundle="${work}/install.sh"
  fi
  [[ -r "$bundle" ]] || die "cannot read the bundle ${bundle}"
  while IFS= read -r image; do
    run_one "$image" "$mode" "$bundle" "$log" || failures=$((failures + 1))
  done <<<"$list"
  if [[ "$failures" -ne 0 ]]; then
    printf 'install-script-distro: %s distribution(s) did not have the expected outcome; log: %s\n' "$failures" "$log" >&2
    return 1
  fi
  printf 'ok: every distribution had its expected outcome (%s); log: %s\n' "$mode" "$log"
}

case "${1:-}" in
matrix)
  shift
  cmd_matrix "$@"
  ;;
list) cmd_list ;;
run)
  shift
  cmd_run "$@"
  ;;
*)
  sed -n 's/^# \{0,1\}//; /^Usage:/,/^$/p' "${BASH_SOURCE[0]}" >&2
  exit 2
  ;;
esac
