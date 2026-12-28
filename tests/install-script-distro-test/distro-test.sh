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
# The APT and DNF/YUM routes first download the keyring that the repositories
# serve (install/lib/common.sh, bootstrap_keyring); production serves it only
# from the first release built with the keyring package. So before the first
# image runs, the harness asks production once per route whether it serves
# that file. 200: the row is judged as listed. 404: the install must stop with
# "Could not download the repository keyring" and install nothing; the row is
# reported as NOT TESTED, never as passed, and the run's summary counts it (the
# row needs no change after that release). Any other answer fails the row. With
# DISTRO_TEST_KEYRING=required a 404 fails too: the check for a published
# release, when the keyrings must be there.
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
# logs; DISTRO_TEST_TIMEOUT (seconds, default 1800) per container;
# DISTRO_TEST_KEYRING (auto, the default, or required); DISTRO_TEST_APT_KEYRING_URL
# and DISTRO_TEST_YUM_KEYRING_URL (the production keyrings by default; the
# harness test points them at a stand-in server).
#
# Needs docker. It starts only containers it names (ah-distro-test-<pid>-<n>)
# and removes only those.

set -uo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"

# IMAGE|OUTCOME|REAL-RUN MATCH|DRY-RUN MATCH|KEYRING ROUTE
#   OUTCOME: installed (exit 0), refused (exit 1) or fails (exit 1).
#   REAL-RUN MATCH: text the real run's output must contain.
#   DRY-RUN MATCH: text the --dry-run output must contain (exit 0 unless the
#   outcome is refused).
#   KEYRING ROUTE: apt or yum where the install downloads that route's keyring
#   first (see above), else empty.
# Known failures (production):
#   - alpine (as of 2026-11-19): https://apk.agent-harbor.com/keys/agent-harbor.rsa.pub answers
#     404, so the key cannot be installed (IS-M3, the Alpine signing key).
# alpine has no bash: --dry-run stops at the `apk add bash` it would run first.
# Debian 11 is not listed: its LTS ended 2026-08-31, and Debian's security pool no
# longer serves the packages its index names (operator decision, Zahary Karadjov,
# 2026-12-10).
installed="Verified: agentharborfs-fuse --help"
plan="agent-harbor tmux"
routes="Nothing was installed. Agent Harbor is also available as:"
no_keyring="Could not download the repository keyring"
EXPECTATIONS=(
  "ubuntu:24.04|installed|${installed}|${plan}|apt"
  "ubuntu:22.04|installed|${installed}|${plan}|apt"
  "debian:12|installed|${installed}|${plan}|apt"
  "fedora:41|installed|${installed}|${plan}|yum"
  "rockylinux:9|installed|${installed}|${plan}|yum"
  "almalinux:9|installed|${installed}|${plan}|yum"
  "quay.io/centos/centos:stream9|installed|${installed}|${plan}|yum"
  "archlinux:latest|installed|${installed}|${plan}"
  "alpine:3.20|fails|Could not fetch https://apk.agent-harbor.com/keys/agent-harbor.rsa.pub|apk add bash"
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

# keyring_url ROUTE: the keyring the install script downloads for ROUTE; the
# same files as install/install-native.sh names under its default repository URLs.
keyring_url() {
  case "$1" in
  apt) printf '%s\n' "${DISTRO_TEST_APT_KEYRING_URL:-https://apt.agent-harbor.com/agent-harbor-archive-keyring.pgp}" ;;
  yum) printf '%s\n' "${DISTRO_TEST_YUM_KEYRING_URL:-https://yum.agent-harbor.com/agent-harbor-archive-keyring.asc}" ;;
  *) return 1 ;;
  esac
}

# The answer for each route, asked once per run by probe_keyrings:
# served, missing (a 404) or "error <what>".
declare -A keyring_state=()
# Rows not tested because production serves no keyring yet.
not_tested=0

# probe_keyrings LOG IMAGE...: ask production, once per route the images use,
# whether it serves the keyring. Only 200 and 404 are answers; a timeout, a
# 5xx or a 403 is an error, which fails the rows of that route.
probe_keyrings() {
  local log="$1" image route url code
  shift
  for image in "$@"; do
    IFS='|' read -r _ _ _ _ route <<<"$(expectation "$image")"
    [[ -n "$route" && -z "${keyring_state[$route]:-}" ]] || continue
    url="$(keyring_url "$route")" || die "unknown keyring route '${route}' for ${image}"
    # -L as the installer's own download (fetch_to); retries cover only
    # transient failures, never a 404.
    code="$(curl -sS -L -o /dev/null -w '%{http_code}' --max-time 30 --retry 2 "$url" 2>>"$log")" || code="${code:-000}"
    case "$code" in
    200) keyring_state[$route]="served" ;;
    404) keyring_state[$route]="missing" ;;
    *) keyring_state[$route]="error HTTP ${code}" ;;
    esac
    printf 'keyring %s: %s (%s)\n' "$route" "${keyring_state[$route]}" "$url" | tee -a "$log"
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
  local image="$1" mode="$2" bundle="$3" log="$4" row outcome real_match dry_match route
  local want_rc want_text name out rc state="" untested=""
  row="$(expectation "$image")"
  IFS='|' read -r _ outcome real_match dry_match route <<<"$row"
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
    [[ -z "$route" ]] || state="${keyring_state[$route]:-error not probed}"
    case "$state" in
    "" | served) ;;
    missing)
      if [[ "${DISTRO_TEST_KEYRING:-auto}" == "required" ]]; then
        printf 'FAIL %s (%s): production serves no %s keyring (404: %s), and DISTRO_TEST_KEYRING=required\n' \
          "$image" "$mode" "$route" "$(keyring_url "$route")" | tee -a "$log" >&2
        return 1
      fi
      # The install must stop at the keyring and install nothing.
      want_rc=1
      want_text="$no_keyring"
      untested=1
      ;;
    *)
      printf 'FAIL %s (%s): cannot tell whether production serves the %s keyring (%s)\n' \
        "$image" "$mode" "$route" "$state" | tee -a "$log" >&2
      return 1
      ;;
    esac
  fi
  name="ah-distro-test-$$-${#started[@]}"
  started+=("$name")
  printf '=== %s (%s): expect exit %s and "%s"\n' "$image" "$mode" "$want_rc" "$want_text" | tee -a "$log"
  out="$(timeout "${DISTRO_TEST_TIMEOUT:-1800}" docker run --rm -i --name "$name" \
    --entrypoint sh "$image" -s -- "${args[@]}" <"$bundle" 2>&1)"
  rc=$?
  printf '%s\n--- exit %s\n' "$out" "$rc" >>"$log"
  if [[ "$rc" -eq "$want_rc" && "$out" == *"$want_text"* && (-z "$untested" || "$out" != *"$installed"*) ]]; then
    if [[ -n "$untested" ]]; then
      printf 'NOT TESTED %s (%s): production has no %s keyring yet; the install stopped at it and installed nothing\n' \
        "$image" "$mode" "$route" | tee -a "$log"
      # A matrix job that exits 0 shows as passed; the annotation puts NOT
      # TESTED on the run's summary page (GitHub Actions workflow commands:
      # https://docs.github.com/en/actions/reference/workflows-and-actions/workflow-commands).
      printf '::warning title=NOT TESTED::%s: production has no %s keyring yet, so the install was not tested\n' "$image" "$route"
      not_tested=$((not_tested + 1))
      return 0
    fi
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
  case "${DISTRO_TEST_KEYRING:-auto}" in auto | required) ;; *) die "DISTRO_TEST_KEYRING must be auto or required" ;; esac
  # A dry run downloads nothing, so only a real install asks about keyrings.
  if [[ "$mode" == "install" ]]; then
    local -a all_images
    mapfile -t all_images <<<"$list"
    probe_keyrings "$log" "${all_images[@]}"
  fi
  while IFS= read -r image; do
    run_one "$image" "$mode" "$bundle" "$log" || failures=$((failures + 1))
  done <<<"$list"
  if [[ "$failures" -ne 0 ]]; then
    printf 'install-script-distro: %s distribution(s) did not have the expected outcome; log: %s\n' "$failures" "$log" >&2
    return 1
  fi
  if [[ "$not_tested" -ne 0 ]]; then
    printf 'ok: every distribution had its expected outcome (%s), but %s install(s) NOT TESTED: production has no keyring yet; log: %s\n' \
      "$mode" "$not_tested" "$log"
    return 0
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
