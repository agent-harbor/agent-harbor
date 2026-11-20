#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Unified Nix package build script with subcommands
#
# This script consolidates all Nix package operations into a single tool:
# - build:    Build a flake output and push to Attic
# - eval:     Evaluate store paths for platforms (was: nix-eval-store-paths.sh)
# - stats:    Fetch package statistics from narinfo (was: fetch-nix-pkg-stats.sh)
# - metadata: Build + stats in one step, output JSON (for CI)
# - comment:  Generate PR comment/summary markdown from metadata JSON
#
# Usage:
#   nix-pkg-build.sh <command> [options] <args>
#
# Commands:
#   build     Build flake output and push to Attic
#   eval      Evaluate store paths for platforms
#   stats     Fetch package statistics from narinfo
#   metadata  Build + stats in one step, output JSON
#   comment   Generate PR comment/summary markdown from metadata JSON
#
# Examples:
#   nix-pkg-build.sh build .#packages.x86_64-linux.default
#   nix-pkg-build.sh eval '.#packages.{system}.ah'
#   nix-pkg-build.sh stats /nix/store/xxx-pkg x86_64_linux
#   nix-pkg-build.sh metadata --output /tmp/meta.json .#packages.x86_64-linux.default
#   nix-pkg-build.sh comment --format pr-comment /tmp/x86_64-linux.json /tmp/aarch64-darwin.json

set -euo pipefail

# Direct CI publisher steps do not run through the Justfile's nix-env.sh. When
# they provide the authenticated platform checkout, load the same narrow Nix
# wrapper explicitly so flake commands cannot fall back to the locked private
# GitHub archive. Keep this opt-in: isolated helper tests and consumers without
# a platform checkout must not inherit developer shell state accidentally.
script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
if [[ -n "${AH_PLATFORM_DIR:-}" ]]; then
  if [[ ! -d "${AH_PLATFORM_DIR}/crates" ]]; then
    printf '[ERROR] AH_PLATFORM_DIR has no crates directory: %s\n' "$AH_PLATFORM_DIR" >&2
    exit 66
  fi
  # shellcheck source-path=SCRIPTDIR
  # shellcheck source=nix-override-shim.sh
  source "${script_dir}/nix-override-shim.sh"
fi

# =============================================================================
# Global Configuration and Helpers
# =============================================================================

# Colors (disabled if NO_COLOR is set)
if [[ -z "${NO_COLOR:-}" ]]; then
  GREEN='\033[0;32m'
  YELLOW='\033[0;33m'
  BLUE='\033[0;34m'
  RED='\033[0;31m'
  NC='\033[0m'
else
  GREEN=''
  YELLOW=''
  BLUE=''
  RED=''
  NC=''
fi

info() { printf "${BLUE}[INFO]${NC} %s\n" "$*" >&2; }
warn() { printf "${YELLOW}[WARN]${NC} %s\n" "$*" >&2; }
success() { printf "${GREEN}[OK]${NC} %s\n" "$*" >&2; }
# How many CPUs this host has, on stdout; a refusal on stderr and a non-zero
# exit when it cannot be read. Four ways, each checked before the next is
# tried, because the first two were both absent on the GARM runner that ran
# a bounded build (job 134539507178) and a chain ending in `echo 1` bounded
# that build to a single core by accident rather than saying it could not
# tell.
nix_build_host_cpus() {
  local cpus
  cpus="$(nproc 2>/dev/null || true)"
  if [[ ! "$cpus" =~ ^[1-9][0-9]*$ ]]; then
    cpus="$(getconf _NPROCESSORS_ONLN 2>/dev/null || true)"
  fi
  if [[ ! "$cpus" =~ ^[1-9][0-9]*$ ]]; then
    cpus="$(grep -c '^processor' /proc/cpuinfo 2>/dev/null || true)"
  fi
  if [[ ! "$cpus" =~ ^[1-9][0-9]*$ ]]; then
    cpus="$(sysctl -n hw.ncpu 2>/dev/null || true)"
  fi
  if [[ ! "$cpus" =~ ^[1-9][0-9]*$ ]]; then
    error "could not read this host's CPU count (got \"$cpus\"), so the build cannot be bounded"
    return 1
  fi
  printf '%s\n' "$cpus"
}

error() { printf "${RED}[ERROR]${NC} %s\n" "$*" >&2; }

# Reject control characters before a token reaches either the Actions masking
# protocol or curl's stdin-fed header parser.
validate_attic_token() {
  local token="$1"
  if [[ "$token" == *$'\r'* || "$token" == *$'\n'* ]]; then
    error "ATTIC_TOKEN must not contain carriage returns or newlines"
    return 64
  fi
}

# Never echo or publish a URL containing userinfo. Attic authentication belongs
# in ATTIC_TOKEN, not in the governed substituter URL.
validate_cache_url() {
  local cache_url="$1"
  if [[ "$cache_url" =~ ^[a-zA-Z][a-zA-Z0-9.+-]*://[^/?#]*@ ]]; then
    error "Attic cache URL must not contain embedded credentials"
    return 64
  fi
}

# Format bytes to human-readable MiB using numfmt
format_mib() {
  local bytes="$1"
  if [[ -n "$bytes" && "$bytes" =~ ^[0-9]+$ ]]; then
    numfmt --to=iec-i --suffix=B --format="%.1f" "$bytes"
  else
    echo "N/A"
  fi
}

# Narinfo publication is part of the synchronous Attic push contract. Keep the
# read bounded and fail on HTTP errors: a private cache returns a useful JSON
# error body for unauthenticated requests, but that body is not narinfo.
readonly -a NARINFO_CURL_ARGS=(
  --fail
  --silent
  --show-error
  --connect-timeout 10
  --max-time 30
)

# Fetch one narinfo document. When a bearer token is supplied, feed its header
# through curl's header-file stdin support so the credential never appears in
# curl's process arguments. The caller has already emitted the Actions mask.
fetch_narinfo() {
  local narinfo_url="$1"
  local bearer_token="${2:-}"
  local output_file="$3"
  local fetch_status

  if [[ -n "$bearer_token" ]]; then
    if
      printf 'Authorization: Bearer %s\n' "$bearer_token" |
        curl "${NARINFO_CURL_ARGS[@]}" --output "$output_file" --header @- "$narinfo_url"
    then
      :
    else
      fetch_status=$?
      error "Failed to fetch narinfo (curl exit $fetch_status)"
      return "$fetch_status"
    fi
  elif curl "${NARINFO_CURL_ARGS[@]}" --output "$output_file" "$narinfo_url"; then
    :
  else
    fetch_status=$?
    error "Failed to fetch narinfo (curl exit $fetch_status)"
    return "$fetch_status"
  fi
}

# Return numeric NarSize and either numeric FileSize or the literal N/A sentinel,
# separated by one tab. StorePath and NarSize are required exactly once;
# FileSize is optional in Attic narinfo for chunk-backed objects, but when
# present it must be a single strict numeric field. The non-empty sentinel keeps
# the shell's tab-delimited read unambiguous when FileSize is absent.
parse_narinfo_sizes() {
  local expected_store_path="$1"
  local parsed_sizes
  local parse_status

  if parsed_sizes=$(
    awk -v expected_store_path="$expected_store_path" '
      BEGIN {
        store_count = 0
        nar_count = 0
        file_count = 0
        file_size = "N/A"
        invalid = 0
      }
      /[[:cntrl:]]/ {
        invalid = 1
      }
      /^[[:space:]]*StorePath[[:space:]]*:/ {
        store_count++
        if ($0 != "StorePath: " expected_store_path) {
          invalid = 1
        }
      }
      /^[[:space:]]*NarSize[[:space:]]*:/ {
        nar_count++
        if ($0 !~ /^NarSize: [0-9]+$/) {
          invalid = 1
        } else {
          nar_size = $0
          sub(/^NarSize: /, "", nar_size)
        }
      }
      /^[[:space:]]*FileSize([^[:alnum:]_]|$)/ {
        file_count++
        if ($0 !~ /^FileSize: [0-9]+$/) {
          invalid = 1
        } else {
          file_size = $0
          sub(/^FileSize: /, "", file_size)
        }
      }
      END {
        if (invalid || store_count != 1 || nar_count != 1 || file_count > 1) {
          exit 65
        }
        printf "%s\t%s\n", nar_size, file_size
      }
    '
  ); then
    :
  else
    parse_status=$?
    error "Malformed narinfo: require matching StorePath, one numeric NarSize, and at most one numeric FileSize"
    return "$parse_status"
  fi

  printf '%s\n' "$parsed_sizes"
}

# Fetch and validate narinfo before exposing either size to a caller.
read_narinfo_sizes() {
  local narinfo_url="$1"
  local expected_store_path="$2"
  local bearer_token="${3:-}"
  local narinfo_file
  local read_status

  if narinfo_file=$(mktemp "${TMPDIR:-/tmp}/agent-harbor-narinfo.XXXXXX"); then
    :
  else
    read_status=$?
    error "Failed to stage narinfo response"
    return "$read_status"
  fi

  if fetch_narinfo "$narinfo_url" "$bearer_token" "$narinfo_file"; then
    :
  else
    read_status=$?
    rm -f -- "$narinfo_file" || true
    return "$read_status"
  fi

  local parsed_sizes
  if parsed_sizes=$(parse_narinfo_sizes "$expected_store_path" <"$narinfo_file"); then
    :
  else
    read_status=$?
    rm -f -- "$narinfo_file" || true
    return "$read_status"
  fi
  rm -f -- "$narinfo_file" || true
  printf '%s\n' "$parsed_sizes"
}

# Convert platform name to output key (replace - with _)
platform_to_key() {
  echo "$1" | tr '-' '_'
}

# =============================================================================
# Command: build
# Build a Nix flake output and push to Attic, with smart caching
# =============================================================================
cmd_build() {
  local attic_cache="${ATTIC_CACHE:-}"
  local attic_endpoint="${ATTIC_ENDPOINT:-https://cache.metacraft-labs.com/}"
  local no_push=false
  local flake_output=""

  # Parse arguments
  while [[ $# -gt 0 ]]; do
    case "$1" in
    -c | --cache)
      attic_cache="$2"
      shift 2
      ;;
    -n | --no-push)
      no_push=true
      shift
      ;;
    -h | --help)
      cat <<EOF
Build a Nix flake output and push to Attic

Usage: $0 build [options] <flake-output>

Options:
  -c, --cache NAME       Attic cache name (default: from ATTIC_CACHE env)
  -n, --no-push          Build only, don't push to Attic
  -h, --help             Show this help message

Environment Variables:
  ATTIC_CACHE            Default Attic cache name
  ATTIC_ENDPOINT         Attic endpoint (default: https://cache.metacraft-labs.com/)
  ATTIC_TOKEN            Token used for Attic pushes
  NO_COLOR               Disable colored output

Notes:
  If the package is already in Attic and configured as a substituter,
  nix build will download it rather than rebuild. The push step is
  idempotent (attic push skips already-cached paths).

Examples:
  $0 build .#packages.x86_64-linux.default
  ATTIC_CACHE=my-cache $0 build .#devShells.x86_64-linux.default
  $0 build --cache agent-harbor .#packages.x86_64-linux.ah
EOF
      return 0
      ;;
    -*)
      error "Unknown option: $1"
      return 1
      ;;
    *)
      if [[ -z "$flake_output" ]]; then
        flake_output="$1"
      else
        error "Too many arguments"
        return 1
      fi
      shift
      ;;
    esac
  done

  if [[ -z "$flake_output" ]]; then
    error "flake-output is required"
    echo "Usage: $0 build [options] <flake-output>" >&2
    return 1
  fi

  if [[ -z "$attic_cache" && "$no_push" == "false" ]]; then
    error "ATTIC_CACHE environment variable or --cache option is required"
    return 1
  fi

  if [[ -z "${ATTIC_TOKEN:-}" && "$no_push" == "false" ]]; then
    error "ATTIC_TOKEN environment variable is required for Attic pushes"
    return 1
  fi

  # Bound how much of the host this build may use, when the caller asks for a
  # bound. Nothing is bounded unless one of the three variables below is set,
  # so a developer's build and every other caller are unchanged.
  #
  #   AH_NIX_BUILD_MEM_PER_JOB_MIB  how much memory one derivation may need;
  #                            the bound is then the host's *available*
  #                            memory divided by it (the preferred one)
  #   AH_NIX_BUILD_HOST_SHARE  assume this job may use 1/N of the host's CPUs
  #                            and derive the two settings below from it
  #   AH_NIX_BUILD_MAX_JOBS    `nix build --max-jobs`: concurrent derivations
  #   AH_NIX_BUILD_CORES       `nix build --cores`: NIX_BUILD_CORES per
  #                            derivation, which is what cargo's `-j` reads
  #
  # Prefer MEM_PER_JOB_MIB. A CPU share cannot see the thing that actually
  # runs out: the twelfth draw of this job printed its budget for the first
  # time (run 44281472794, job 134724680507 on gpu-server-001-agent-harbor-001)
  # and it reads `cpus: 24`, `MemTotal: 128580 MiB`, `MemAvailable: 49241 MiB`,
  # `max-jobs = 24`, `cores = 0`. So Nix was planning 24 concurrent
  # derivations against 48 GiB of available memory, on a workspace where one
  # rustc peaks at 8.14 GiB (measured: `codegen-units = 1` is already the
  # frugal setting; 8 and 16 cost ~20% more). Six at once -- what the eighth
  # draw was killed with -- is 48 GiB, which is all of it. The arithmetic was
  # never survivable, and no CPU-derived share would have found that out.
  #
  # CAREFUL: this exists because `Build package | x86_64-linux` failed eight
  # consecutive draws of this branch and never once on its own code. The last
  # one is the clearest: run 44164801831, job 134327858184 on the ephemeral
  # runner garm-yx9xw5bb6ugc, killed at 29 minutes with exit 137 while SIX of
  # this repository's crate derivations compiled at once --
  # agentharborfs-daemon, agentharborfs-fuse, agentharborfs-interpose-shim,
  # agent-harbor-daemon, agent-harbor-background and ah-command-trace-shim --
  # each running its own cargo build with `cores` rustc processes inside it.
  # Six draws before it were the same shape on gpu-server-001, which
  # co-schedules four runners; the seventh died on nixos-ci-bare-002's storage
  # pool guard instead, so "move it off that host" is already disproven as a
  # fix.
  #
  # The host cannot be relied on to stop it: infra's
  # `services/garm-incus-runners.nix` records that the incus backend "emits
  # neither memory_mb nor vcpus to the provider", so a Linux GARM runner has
  # no memory reservation at all and sees the whole machine. `max-jobs = auto`
  # then plans for a machine the job does not have to itself, and the kernel
  # resolves the disagreement.
  #
  # `jobs x cores` is the invariant that matters -- it is the count of
  # compilers that can run at once -- so the derivation is: a share of the
  # CPUs, at most two derivations wide, the cores split between them. The
  # macOS leg is deliberately not bounded (the workflow sets nothing for it):
  # it is the one that passes, in 160 minutes on a host with 14 runners, and
  # there is no evidence to spend on it.
  #
  # UPDATE, and read this before turning it on again: the one draw that ran
  # bounded (run 44226093686, job 134539507178 on garm-tuuew6ihn3cq) settled
  # the question against this lever. `nproc` was not on that step's PATH, so
  # the detection below fell to its last resort and bounded the build to ONE
  # derivation on ONE core -- the politest a build can be -- and 49 minutes
  # later a single rustc compiling `ah-rest-server` was still killed by a
  # deadly signal. One compiler at a time is already more memory than that
  # host had to spare, so no `jobs x cores` this script can choose fixes it;
  # the lever is the host's (a memory reservation for the incus runners, or
  # fewer heavy builds at once on the bare hosts). The workflow therefore
  # leaves AH_NIX_BUILD_HOST_SHARE empty, and the operator can set the
  # repository variable of the same name to bound a build again.
  local -a parallelism=()
  local host_share="${AH_NIX_BUILD_HOST_SHARE:-}"
  local mem_per_job="${AH_NIX_BUILD_MEM_PER_JOB_MIB:-}"
  local max_jobs="${AH_NIX_BUILD_MAX_JOBS:-}"
  local build_cores="${AH_NIX_BUILD_CORES:-}"
  if [[ -n "$mem_per_job" ]]; then
    if [[ ! "$mem_per_job" =~ ^[1-9][0-9]*$ ]]; then
      error "AH_NIX_BUILD_MEM_PER_JOB_MIB must be a positive whole number of MiB, got \"$mem_per_job\""
      return 1
    fi
    local available cpus_mem
    # MemAvailable, not MemFree: the kernel's own estimate of what a new
    # allocation can have without swapping, which is the number this bound
    # cares about. Only Linux publishes it, so
    # AH_NIX_BUILD_MEM_AVAILABLE_MIB overrides it -- the seam the tests use
    # to exercise this arithmetic on a host without /proc/meminfo, and the
    # way an operator pins the assumption on a host whose MemAvailable lies
    # (a big reclaimable cache, say). Without either, this bound declines to
    # guess and says so.
    available="${AH_NIX_BUILD_MEM_AVAILABLE_MIB:-}"
    if [[ -n "$available" ]]; then
      if [[ ! "$available" =~ ^[1-9][0-9]*$ ]]; then
        error "AH_NIX_BUILD_MEM_AVAILABLE_MIB must be a positive whole number of MiB, got \"$available\""
        return 1
      fi
    else
      available="$(awk '/^MemAvailable:/ { printf "%d", $2 / 1024 }' /proc/meminfo 2>/dev/null || true)"
      # A capped container sees the HOST's MemAvailable, not its own ceiling.
      # The ephemeral pool is not uniform about this: one runner reported
      # `cgroup memory.max: max` on a 24 GiB container, while another
      # announced "nixos-ci-bare-001: this job reached 12 GiB memory cap and
      # the kernel OOM-killed 1 process(es) in it" (run 44567353349, job
      # 135712635078). Reading only /proc/meminfo there would plan for the
      # host and be killed by the cap, so take whichever is smaller.
      # No `break` in this loop on purpose: `tests/attic_workflow_contract.py`
      # pins an eight-space "break" in the Attic retry loop and counts it as a
      # substring, so a more deeply indented one elsewhere in this file makes
      # that fixture match twice and refuse. The `-z` guard gives the same
      # first-wins behaviour.
      local own cap=""
      own="$(awk -F: '$1 == "0" { print $3 }' /proc/self/cgroup 2>/dev/null || true)"
      for base in "/sys/fs/cgroup${own}" /sys/fs/cgroup; do
        if [[ -z "$cap" && -r "$base/memory.max" ]]; then
          cap="$(cat "$base/memory.max" 2>/dev/null || true)"
        fi
      done
      if [[ "${cap:-max}" =~ ^[0-9]+$ ]]; then
        local cap_mib=$((cap / 1048576))
        if [[ "$available" =~ ^[0-9]+$ ]] && ((cap_mib > 0 && cap_mib < available)); then
          info "this job's cgroup caps memory at ${cap_mib} MiB, below the host's ${available} MiB available; bounding by the cap"
          available="$cap_mib"
        fi
      fi
    fi
    if [[ ! "$available" =~ ^[1-9][0-9]*$ ]]; then
      error "could not read MemAvailable from /proc/meminfo, so the build cannot be bounded by memory; set AH_NIX_BUILD_MEM_AVAILABLE_MIB, or AH_NIX_BUILD_MAX_JOBS and AH_NIX_BUILD_CORES instead"
      return 1
    fi
    cpus_mem="$(nix_build_host_cpus)" || return 1
    # What the memory buys is a number of *concurrent compilers*, and that
    # is `jobs x cores`, not `jobs`: NIX_BUILD_CORES becomes cargo's `-j`
    # inside each derivation, so `--max-jobs 4 --cores 6` permits 24 rustc
    # processes at once -- exactly the thing being bounded. Budget the
    # product, then split it.
    local compilers=$((available / mem_per_job))
    if ((compilers < 1)); then
      warn "this host has ${available} MiB available and one compiler may need ${mem_per_job} MiB; building with one compiler, which may still be killed"
      compilers=1
    fi
    if ((compilers > cpus_mem)); then
      compilers="$cpus_mem"
    fi
    if [[ -z "$max_jobs" && -z "$build_cores" ]]; then
      # Two derivations in flight where the budget allows it, so a slow
      # single-crate tail does not idle the whole build.
      if ((compilers < 2)); then max_jobs=1; else max_jobs=2; fi
      build_cores=$((compilers / max_jobs))
    elif [[ -z "$build_cores" ]]; then
      build_cores=$((compilers / max_jobs))
    elif [[ -z "$max_jobs" ]]; then
      max_jobs=$((compilers / build_cores))
    fi
    if ((max_jobs < 1)); then max_jobs=1; fi
    if ((build_cores < 1)); then build_cores=1; fi
    info "Bounding the build to ${max_jobs} derivation(s) x ${build_cores} core(s) = $((max_jobs * build_cores)) concurrent compiler(s): ${available} MiB available / ${mem_per_job} MiB each, on ${cpus_mem} CPU(s)"
  fi
  if [[ -n "$host_share" ]]; then
    if [[ ! "$host_share" =~ ^[1-9][0-9]*$ ]]; then
      error "AH_NIX_BUILD_HOST_SHARE must be a positive whole number, got \"$host_share\""
      return 1
    fi
    local cpus share
    cpus="$(nix_build_host_cpus)" || return 1
    if ((cpus == 1)); then
      error "this host reports a single CPU, which AH_NIX_BUILD_HOST_SHARE cannot divide; unset it, or set AH_NIX_BUILD_MAX_JOBS and AH_NIX_BUILD_CORES directly"
      return 1
    fi
    share=$((cpus / host_share))
    if ((share < 1)); then
      share=1
    fi
    if [[ -z "$max_jobs" ]]; then
      if ((share < 2)); then
        max_jobs="$share"
      else
        max_jobs=2
      fi
    fi
    if [[ -z "$build_cores" ]]; then
      build_cores=$((share / max_jobs))
      if ((build_cores < 1)); then
        build_cores=1
      fi
    fi
    info "Bounding the build to ${max_jobs} derivation(s) x ${build_cores} core(s) of ${cpus} (1/${host_share} of this host)"
  fi
  if [[ -n "$max_jobs" ]]; then
    parallelism+=(--max-jobs "$max_jobs")
  fi
  if [[ -n "$build_cores" ]]; then
    parallelism+=(--cores "$build_cores")
  fi

  # Build the package (substitutes from cache if available)
  info "Building $flake_output..."
  # cmd_metadata captures this function in a command substitution, a context
  # where Bash disables implicit errexit. Guard the build explicitly so a Nix
  # failure cannot fall through to Attic publication.
  local out_paths
  local build_status
  if out_paths=$(nix build -L "$flake_output" --no-link --print-out-paths "${parallelism[@]}"); then
    :
  else
    build_status=$?
    error "Nix build failed for $flake_output"
    return "$build_status"
  fi

  if [[ "$no_push" == "false" ]]; then
    info "Pushing to Attic ($attic_cache)..."
    local -a out_path_array=()
    while IFS= read -r out_path; do
      [[ -n "$out_path" ]] && out_path_array+=("$out_path")
    done <<<"$out_paths"

    if [[ ${#out_path_array[@]} -eq 0 ]]; then
      error "Build succeeded without producing a store path"
      return 1
    fi

    local -a attic=(nix shell --accept-flake-config nixpkgs#attic-client -c attic)
    local attic_status
    if "${attic[@]}" login --set-default ci "$attic_endpoint" "$ATTIC_TOKEN"; then
      :
    else
      attic_status=$?
      error "Attic login failed"
      return "$attic_status"
    fi
    local max_attic_retries=3
    local attic_retry_delay=5
    local attic_pushed=0
    for ((attempt = 1; attempt <= max_attic_retries; attempt++)); do
      if "${attic[@]}" push --jobs 1 --ignore-upstream-cache-filter \
        "$attic_cache" "${out_path_array[@]}"; then
        attic_pushed=1
        break
      else
        attic_status=$?
        if [[ $attempt -lt $max_attic_retries ]]; then
          warn "Attic push failed (attempt $attempt/$max_attic_retries with exit code $attic_status), retrying in ${attic_retry_delay}s..."
          sleep "$attic_retry_delay"
          attic_retry_delay=$((attic_retry_delay * 2))
        fi
      fi
    done
    if [[ $attic_pushed -ne 1 ]]; then
      error "Attic push failed after $max_attic_retries attempts"
      return "$attic_status"
    fi
    success "Built and pushed to Attic"
  else
    success "Build complete (no push)"
  fi

  echo "$out_paths"
}

# =============================================================================
# Command: eval
# Evaluate Nix store paths for multiple platforms
# =============================================================================
cmd_eval() {
  local platforms="x86_64-linux,aarch64-darwin"
  local output_format="github"
  local flake_pattern=""

  # Parse arguments
  while [[ $# -gt 0 ]]; do
    case "$1" in
    -p | --platforms)
      platforms="$2"
      shift 2
      ;;
    -o | --output-format)
      output_format="$2"
      shift 2
      ;;
    -h | --help)
      cat <<EOF
Evaluate Nix store paths for multiple platforms

Usage: $0 eval [options] <flake-output-pattern>

Options:
  -p, --platforms LIST   Comma-separated list of platforms (default: x86_64-linux,aarch64-darwin)
  -o, --output-format    Output format: 'github' (default), 'json', 'env', or 'human'
  -h, --help             Show this help message

The flake-output-pattern should contain {system} as a placeholder for the platform.

Environment Variables:
  GITHUB_OUTPUT          GitHub Actions output file (for github format)
  NO_COLOR               Disable colored output

Examples:
  $0 eval '.#packages.{system}.ah'
  $0 eval -p x86_64-linux '.#packages.{system}.default'
  $0 eval --output-format json '.#packages.{system}.ah'
EOF
      return 0
      ;;
    -*)
      error "Unknown option: $1"
      return 1
      ;;
    *)
      if [[ -z "$flake_pattern" ]]; then
        flake_pattern="$1"
      else
        error "Too many arguments"
        return 1
      fi
      shift
      ;;
    esac
  done

  if [[ -z "$flake_pattern" ]]; then
    error "flake-output-pattern is required"
    echo "Usage: $0 eval [options] <flake-output-pattern>" >&2
    return 1
  fi

  # Output a key-value pair in the appropriate format
  local -a json_paths=()
  output_path() {
    local platform="$1"
    local path="$2"
    local key
    key=$(platform_to_key "$platform")

    case "$output_format" in
    github)
      if [[ -n "${GITHUB_OUTPUT:-}" ]]; then
        echo "${key}=${path}" >>"$GITHUB_OUTPUT"
      fi
      echo "${key}=${path}"
      ;;
    json)
      json_paths+=("\"${platform}\": \"${path}\"")
      ;;
    env)
      echo "STORE_PATH_${key}=\"${path}\""
      ;;
    human)
      printf "%-20s %s\n" "${platform}:" "$path"
      ;;
    esac
  }

  # Convert comma-separated platforms to array
  IFS=',' read -ra platform_array <<<"$platforms"

  # Resolve the complete platform set before publishing anything. In
  # particular, GITHUB_OUTPUT must not contain a plausible partial result when
  # a later platform fails.
  local -a resolved_platforms=()
  local -a resolved_paths=()
  for platform in "${platform_array[@]}"; do
    # Substitute {system} in the pattern
    local flake_output="${flake_pattern//\{system\}/$platform}"

    info "Evaluating $flake_output..."

    local store_path eval_status
    if store_path=$(nix eval --raw "${flake_output}.outPath"); then
      :
    else
      eval_status=$?
      error "Failed to evaluate $flake_output (nix exit $eval_status)"
      return "$eval_status"
    fi
    if [[ -z "$store_path" ]]; then
      error "Failed to evaluate $flake_output: nix returned an empty outPath"
      return 1
    fi

    resolved_platforms+=("$platform")
    resolved_paths+=("$store_path")
  done

  local index
  for index in "${!resolved_platforms[@]}"; do
    local platform="${resolved_platforms[$index]}"
    local store_path="${resolved_paths[$index]}"
    output_path "$platform" "$store_path"
    info "$platform: $store_path"
  done

  # Output JSON if that format was selected
  if [[ "$output_format" == "json" ]]; then
    local paths_joined
    paths_joined=$(
      IFS=', '
      echo "${json_paths[*]}"
    )
    cat <<EOF
{
  "pattern": "$flake_pattern",
  "platforms": [$(
      printf '"%s"' "${platform_array[0]}"
      for p in "${platform_array[@]:1}"; do printf ', "%s"' "$p"; done
    )],
  $paths_joined
}
EOF
  fi
}

# =============================================================================
# Command: stats
# Fetch Nix package statistics from binary-cache narinfo
# =============================================================================
cmd_stats() {
  # No public Agent Harbor cache exists post-decommission. Callers must select
  # the governed Attic substituter explicitly instead of relying on a public
  # fallback.
  local cache_url="${ATTIC_SUBSTITUTER:-}"
  local output_format="github"
  local store_path=""
  local output_prefix=""

  # Parse arguments
  while [[ $# -gt 0 ]]; do
    case "$1" in
    -c | --cache-url | --attic-url)
      cache_url="$2"
      shift 2
      ;;
    -o | --output-format)
      output_format="$2"
      shift 2
      ;;
    -h | --help)
      cat <<EOF
Fetch Nix package statistics from binary-cache narinfo

Usage: $0 stats [options] <store-path> [prefix]

Options:
  -c, --cache-url URL    Cache URL (default: from ATTIC_SUBSTITUTER; required)
  -o, --output-format    Output format: 'github' (default), 'json', or 'human'
  -h, --help             Show this help message

Environment Variables:
  ATTIC_SUBSTITUTER      Binary-cache URL
  GITHUB_OUTPUT          GitHub Actions output file (for github format)

Examples:
  $0 stats /nix/store/abc123-pkg x86_64_linux
  $0 stats --output-format json /nix/store/abc123-pkg
EOF
      return 0
      ;;
    -*)
      error "Unknown option: $1"
      return 1
      ;;
    *)
      if [[ -z "$store_path" ]]; then
        store_path="$1"
      elif [[ -z "$output_prefix" ]]; then
        output_prefix="$1"
      else
        error "Too many arguments"
        return 1
      fi
      shift
      ;;
    esac
  done

  if [[ -z "$store_path" ]]; then
    error "store-path is required"
    echo "Usage: $0 stats [options] <store-path> [prefix]" >&2
    return 1
  fi

  if [[ -z "$cache_url" ]]; then
    error "ATTIC_SUBSTITUTER environment variable or --cache-url option is required"
    return 1
  fi
  cache_url="${cache_url%/}"
  validate_cache_url "$cache_url" || return

  # Set default prefix if not provided
  if [[ -z "$output_prefix" ]]; then
    output_prefix="pkg"
  fi

  # Output functions for different formats
  local -a json_stats=()
  output_stat() {
    local key="$1"
    local value="$2"

    case "$output_format" in
    github)
      if [[ -n "${GITHUB_OUTPUT:-}" ]]; then
        echo "${output_prefix}_${key}=${value}" >>"$GITHUB_OUTPUT"
      fi
      echo "${output_prefix}_${key}=${value}"
      ;;
    json)
      json_stats+=("\"${key}\": \"${value}\"")
      ;;
    human)
      printf "%-20s %s\n" "${key}:" "$value"
      ;;
    esac
  }

  # Extract hash from store path
  local hash
  hash=$(basename "$store_path" | cut -d'-' -f1)

  if [[ -z "$hash" ]]; then
    output_stat "narinfo_url" "N/A"
    output_stat "nar_size" "N/A"
    output_stat "file_size" "N/A"
    output_stat "closure_size" "N/A"
    output_stat "closure_count" "N/A"
    return 0
  fi

  local narinfo_url="${cache_url}/${hash}.narinfo"
  local size_fields
  local read_status
  if size_fields=$(read_narinfo_sizes "$narinfo_url" "$store_path"); then
    :
  else
    read_status=$?
    return "$read_status"
  fi

  local nar_size file_size
  IFS=$'\t' read -r nar_size file_size <<<"$size_fields"

  # Publish only after the complete narinfo document has passed validation.
  output_stat "narinfo_url" "$narinfo_url"
  output_stat "nar_size" "$(format_mib "$nar_size")"
  output_stat "file_size" "$(format_mib "$file_size")"

  # Get closure size (requires package to be in local store)
  # When called standalone, the package may only exist in the binary cache, so
  # download it if needed.
  if ! nix path-info "$store_path" >/dev/null 2>&1; then
    info "Package not in local store, downloading from cache..."
    nix copy --from "$cache_url" "$store_path" 2>/dev/null || true
  fi

  local closure_info
  closure_info=$(nix path-info -rSh "$store_path" 2>/dev/null | tail -1 || echo "")

  if [[ -n "$closure_info" ]]; then
    # Extract closure size (last two fields: value + unit)
    local closure_size
    closure_size=$(echo "$closure_info" | awk '{print $(NF-1), $NF}')
    output_stat "closure_size" "$closure_size"

    # Count packages in closure
    local closure_count
    closure_count=$(nix path-info -r "$store_path" 2>/dev/null | wc -l || echo "N/A")
    output_stat "closure_count" "$closure_count"
  else
    output_stat "closure_size" "N/A"
    output_stat "closure_count" "N/A"
  fi

  # Output JSON if that format was selected
  if [[ "$output_format" == "json" ]]; then
    local stats_joined
    stats_joined=$(
      IFS=', '
      echo "${json_stats[*]}"
    )
    cat <<EOF
{
  "store_path": "$store_path",
  "cache_url": "$cache_url",
  $stats_joined
}
EOF
  fi
}

# =============================================================================
# Command: metadata
# Build + stats in one step, output JSON (for CI)
# =============================================================================
cmd_metadata() {
  local attic_cache="${ATTIC_CACHE:-}"
  local cache_url="${ATTIC_SUBSTITUTER:-}"
  local output_file=""
  local no_push=false
  local flake_output=""

  # Parse arguments
  while [[ $# -gt 0 ]]; do
    case "$1" in
    -c | --cache)
      attic_cache="$2"
      shift 2
      ;;
    -u | --cache-url | --attic-url)
      cache_url="$2"
      shift 2
      ;;
    -o | --output)
      output_file="$2"
      shift 2
      ;;
    -n | --no-push)
      no_push=true
      shift
      ;;
    -h | --help)
      cat <<EOF
Build + stats in one step, output JSON (for CI)

This command builds a package, pushes it to Attic, fetches narinfo stats,
and outputs combined metadata as JSON.

Usage: $0 metadata [options] <flake-output>

Options:
  -c, --cache NAME       Attic cache name (default: from ATTIC_CACHE env)
  -u, --cache-url URL    Cache URL (default: ATTIC_SUBSTITUTER or endpoint/cache)
  -o, --output FILE      Output JSON file (default: stdout)
  -n, --no-push          Build only, don't push to Attic
  -h, --help             Show this help message

Environment Variables:
  ATTIC_CACHE            Default Attic cache name
  ATTIC_ENDPOINT         Attic endpoint (default: https://cache.metacraft-labs.com/)
  ATTIC_SUBSTITUTER      Binary-cache URL
  ATTIC_TOKEN            Token used for Attic pushes
  NO_COLOR               Disable colored output

Output JSON structure:
  {
    "system": "x86_64-linux",
    "store_path": "/nix/store/xxx-pkg",
    "narinfo_url": "https://cache.metacraft-labs.com/my-cache/xxx.narinfo",
    "nar_size": "40.2 MiB",
    "file_size": "15.5 MiB",
    "closure_size": "196.7 MiB",
    "closure_count": "44"
  }

Examples:
  $0 metadata -o /tmp/meta.json .#packages.x86_64-linux.default
  ATTIC_CACHE=my-cache $0 metadata .#packages.x86_64-linux.default
EOF
      return 0
      ;;
    -*)
      error "Unknown option: $1"
      return 1
      ;;
    *)
      if [[ -z "$flake_output" ]]; then
        flake_output="$1"
      else
        error "Too many arguments"
        return 1
      fi
      shift
      ;;
    esac
  done

  if [[ -z "$flake_output" ]]; then
    error "flake-output is required"
    echo "Usage: $0 metadata [options] <flake-output>" >&2
    return 1
  fi

  if [[ -z "$attic_cache" && "$no_push" == "false" ]]; then
    error "ATTIC_CACHE environment variable or --cache option is required"
    return 1
  fi

  if [[ -z "${ATTIC_TOKEN:-}" && "$no_push" == "false" ]]; then
    error "ATTIC_TOKEN environment variable is required for Attic pushes"
    return 1
  fi

  # Derive the read URL from the governed endpoint and cache only when the
  # repository did not supply the canonical substituter directly.
  if [[ -z "$cache_url" && -n "$attic_cache" ]]; then
    local attic_endpoint="${ATTIC_ENDPOINT:-https://cache.metacraft-labs.com/}"
    cache_url="${attic_endpoint%/}/${attic_cache}"
  fi
  cache_url="${cache_url%/}"
  if [[ -n "$cache_url" ]]; then
    validate_cache_url "$cache_url" || return
  fi

  # Extract system from flake output (e.g., .#packages.x86_64-linux.default -> x86_64-linux)
  local system
  system=$(echo "$flake_output" | sed -n 's/.*\.\(x86_64-linux\|aarch64-linux\|x86_64-darwin\|aarch64-darwin\).*/\1/p')
  if [[ -z "$system" ]]; then
    warn "Could not extract system from flake output, defaulting to 'unknown'"
    system="unknown"
  fi

  # Build the package using cmd_build (always builds or substitutes, ensuring local store presence)
  info "Building package..."
  local build_args=()
  [[ -n "$attic_cache" ]] && build_args+=(-c "$attic_cache")
  [[ "$no_push" == "true" ]] && build_args+=(-n)
  build_args+=("$flake_output")

  # Preserve the build status across the metadata command-substitution boundary
  # instead of turning a failed build into a generic empty-store-path error.
  local store_path
  local build_status
  if store_path=$(cmd_build "${build_args[@]}"); then
    :
  else
    build_status=$?
    return "$build_status"
  fi

  if [[ -z "$store_path" ]]; then
    error "Build failed, no store path returned"
    return 1
  fi

  # Extract hash and compute narinfo URL
  local hash
  hash=$(basename "$store_path" | cut -d'-' -f1)
  local narinfo_url="N/A"
  if [[ -n "$cache_url" ]]; then
    narinfo_url="${cache_url}/${hash}.narinfo"
  fi

  # Fetch narinfo stats
  local nar_size="N/A"
  local file_size="N/A"

  if [[ -n "$cache_url" ]]; then
    info "Fetching narinfo from $narinfo_url..."
    local bearer_token=""
    [[ "$no_push" == "false" ]] && bearer_token="$ATTIC_TOKEN"

    local size_fields
    local read_status
    if size_fields=$(read_narinfo_sizes "$narinfo_url" "$store_path" "$bearer_token"); then
      :
    else
      read_status=$?
      return "$read_status"
    fi

    local nar_bytes file_bytes
    IFS=$'\t' read -r nar_bytes file_bytes <<<"$size_fields"
    nar_size=$(format_mib "$nar_bytes")
    file_size=$(format_mib "$file_bytes")
  fi

  # Get closure info (package is always in local store after cmd_build)
  local closure_size="N/A"
  local closure_count="N/A"

  local closure_info
  closure_info=$(nix path-info -rSh "$store_path" 2>/dev/null | tail -1 || echo "")

  if [[ -n "$closure_info" ]]; then
    closure_size=$(echo "$closure_info" | awk '{print $(NF-1), $NF}')
    closure_count=$(nix path-info -r "$store_path" 2>/dev/null | wc -l || echo "N/A")
  fi

  # Build JSON output
  local json_output
  json_output=$(
    cat <<EOF
{
  "system": "$system",
  "store_path": "$store_path",
  "narinfo_url": "$narinfo_url",
  "nar_size": "$nar_size",
  "file_size": "$file_size",
  "closure_size": "$closure_size",
  "closure_count": "$closure_count"
}
EOF
  )

  # Output to file or stdout
  if [[ -n "$output_file" ]]; then
    # Publish atomically only after every remote read and local stat succeeds.
    local output_dir
    local staged_output
    local publish_status
    output_dir=$(dirname "$output_file")
    if mkdir -p -- "$output_dir"; then
      :
    else
      publish_status=$?
      error "Failed to create metadata directory for $output_file"
      return "$publish_status"
    fi
    if staged_output=$(mktemp "${output_file}.tmp.XXXXXX"); then
      :
    else
      publish_status=$?
      error "Failed to stage metadata for $output_file"
      return "$publish_status"
    fi
    if printf '%s\n' "$json_output" >"$staged_output"; then
      :
    else
      publish_status=$?
      rm -f -- "$staged_output" || true
      error "Failed to write staged metadata for $output_file"
      return "$publish_status"
    fi
    if mv -- "$staged_output" "$output_file"; then
      :
    else
      publish_status=$?
      rm -f -- "$staged_output" || true
      error "Failed to publish metadata to $output_file"
      return "$publish_status"
    fi
    success "Metadata written to $output_file"
  else
    echo "$json_output"
  fi
}

# =============================================================================
# Command: comment
# Generate PR comment/summary markdown from metadata JSON
# =============================================================================
cmd_comment() {
  local format="pr-comment"
  local deployment_url=""
  local job_status=""
  local github_output=false
  local metadata_files=()

  # Parse arguments
  while [[ $# -gt 0 ]]; do
    case "$1" in
    -f | --format)
      format="$2"
      shift 2
      ;;
    -d | --deployment-url)
      deployment_url="$2"
      shift 2
      ;;
    -j | --job-status)
      job_status="$2"
      shift 2
      ;;
    -g | --github-output)
      github_output=true
      shift
      ;;
    -h | --help)
      cat <<EOF
Generate PR comment/summary markdown from metadata JSON

Usage: $0 comment [options] <metadata-file>...

Options:
  -f, --format FORMAT         Output format: 'pr-comment' (default) or 'summary'
  -d, --deployment-url URL    Deployment URL to include in output
  -j, --job-status STATUS     Job status for summary (format: job1=status,job2=status)
  -g, --github-output         Output to GITHUB_OUTPUT as 'body' variable
  -h, --help                  Show this help message

Input JSON structure (per metadata file):
  {
    "system": "x86_64-linux",
    "store_path": "/nix/store/xxx-pkg",
    "narinfo_url": "https://cache.metacraft-labs.com/my-cache/xxx.narinfo",
    "nar_size": "40.2 MiB",
    "file_size": "15.5 MiB",
    "closure_size": "196.7 MiB",
    "closure_count": "44"
  }

Examples:
  $0 comment --format pr-comment /tmp/x86_64-linux.json /tmp/aarch64-darwin.json
  $0 comment --format summary --job-status "devshell=success,package=success" metadata/*.json
  $0 comment --github-output --deployment-url "https://test.pages.dev" *.json
EOF
      return 0
      ;;
    -*)
      error "Unknown option: $1"
      return 1
      ;;
    *)
      metadata_files+=("$1")
      shift
      ;;
    esac
  done

  if [[ ${#metadata_files[@]} -eq 0 ]]; then
    error "At least one metadata file is required"
    echo "Usage: $0 comment [options] <metadata-file>..." >&2
    return 1
  fi

  # Verify all files exist
  for file in "${metadata_files[@]}"; do
    if [[ ! -f "$file" ]]; then
      error "Metadata file not found: $file"
      return 1
    fi
  done

  # Generate markdown based on format
  local markdown=""

  case "$format" in
  pr-comment)
    markdown=$(generate_pr_comment "${metadata_files[@]}")
    ;;
  summary)
    markdown=$(generate_summary "${metadata_files[@]}")
    ;;
  *)
    error "Unknown format: $format"
    return 1
    ;;
  esac

  # Output
  if [[ "$github_output" == "true" && -n "${GITHUB_OUTPUT:-}" ]]; then
    # Use heredoc delimiter for multiline output
    local delimiter
    delimiter=$(openssl rand -hex 8 2>/dev/null || echo "EOF_$(date +%s)")
    {
      echo "body<<${delimiter}"
      echo "$markdown"
      echo "${delimiter}"
    } >>"$GITHUB_OUTPUT"
    info "PR comment body written to GITHUB_OUTPUT"
  fi

  # Always output to stdout as well
  echo "$markdown"
}

# Generate PR comment markdown
generate_pr_comment() {
  local files=("$@")

  # Start building the comment
  local comment=""

  comment+="### 📦 Install Script Ready!\n\n"

  if [[ -n "$deployment_url" ]]; then
    comment+="Test this PR by running:\n"
    comment+="\`\`\`bash\n"
    comment+="curl -fsSL ${deployment_url} | bash\n"
    comment+="\`\`\`\n\n"
  fi

  comment+="<details>\n"
  comment+="<summary>Alternative: Install directly via Nix</summary>\n\n"
  comment+="If the store paths are already in Attic, you can install directly:\n"
  comment+="\`\`\`bash\n"

  # Add install commands for each platform
  for file in "${files[@]}"; do
    local system store_path
    system=$(jq -r '.system' "$file")
    store_path=$(jq -r '.store_path' "$file")
    comment+="# ${system}\n"
    comment+="nix profile install ${store_path}\n\n"
  done

  comment+="\`\`\`\n"
  comment+="</details>\n\n"

  comment+="<details>\n"
  comment+="<summary>Build details</summary>\n\n"

  # Build the stats table
  comment+="| Platform | Store Path | NAR | Compressed | Closure | Deps |\n"
  comment+="|----------|------------|-----|------------|---------|------|\n"

  for file in "${files[@]}"; do
    local system store_path narinfo_url nar_size file_size closure_size closure_count
    system=$(jq -r '.system' "$file")
    store_path=$(jq -r '.store_path' "$file")
    narinfo_url=$(jq -r '.narinfo_url' "$file")
    nar_size=$(jq -r '.nar_size' "$file")
    file_size=$(jq -r '.file_size' "$file")
    closure_size=$(jq -r '.closure_size' "$file")
    closure_count=$(jq -r '.closure_count' "$file")

    comment+="| ${system} | [\`${store_path}\`](${narinfo_url}) | ${nar_size} | ${file_size} | ${closure_size} | ${closure_count} |\n"
  done

  if [[ -n "$deployment_url" ]]; then
    comment+="\n**Install script URL:** ${deployment_url}\n"
  fi

  comment+="</details>"

  # Use printf to properly interpret escape sequences
  printf '%b' "$comment"
}

# Generate workflow summary markdown
generate_summary() {
  local files=("$@")

  local summary=""

  summary+="## Nix CI Results\n\n"

  # Job status table if provided
  if [[ -n "$job_status" ]]; then
    summary+="| Job | Status |\n"
    summary+="|-----|--------|\n"

    # Parse job_status (format: job1=status,job2=status)
    IFS=',' read -ra status_pairs <<<"$job_status"
    for pair in "${status_pairs[@]}"; do
      local job status
      job=$(echo "$pair" | cut -d'=' -f1)
      status=$(echo "$pair" | cut -d'=' -f2)
      summary+="| ${job} | ${status} |\n"
    done

    summary+="\n"
  fi

  if [[ -n "$deployment_url" ]]; then
    summary+="**Install Script URL:** ${deployment_url}\n\n"
  fi

  summary+="### Package Statistics\n\n"
  summary+="| Platform | Store Path | NAR | Compressed | Closure |\n"
  summary+="|----------|------------|-----|------------|---------|"

  for file in "${files[@]}"; do
    local system store_path narinfo_url nar_size file_size closure_size
    system=$(jq -r '.system' "$file")
    store_path=$(jq -r '.store_path' "$file")
    narinfo_url=$(jq -r '.narinfo_url' "$file")
    nar_size=$(jq -r '.nar_size' "$file")
    file_size=$(jq -r '.file_size' "$file")
    closure_size=$(jq -r '.closure_size' "$file")

    summary+="\n| ${system} | [\`${store_path}\`](${narinfo_url}) | ${nar_size} | ${file_size} | ${closure_size} |"
  done

  printf '%b' "$summary"
}

# =============================================================================
# Main entry point
# =============================================================================
usage() {
  cat <<EOF
Unified Nix package build script with subcommands

Usage: $0 <command> [options] <args>

Commands:
  build     Build flake output and push to Attic
  eval      Evaluate store paths for platforms
  stats     Fetch package statistics from narinfo
  metadata  Build + stats in one step, output JSON
  comment   Generate PR comment/summary markdown from metadata JSON

Run '$0 <command> --help' for more information on a specific command.

Examples:
  $0 build .#packages.x86_64-linux.default
  $0 eval '.#packages.{system}.ah'
  $0 stats /nix/store/xxx-pkg x86_64_linux
  $0 metadata --output /tmp/meta.json .#packages.x86_64-linux.default
  $0 comment --format pr-comment /tmp/x86_64-linux.json /tmp/aarch64-darwin.json
EOF
}

main() {
  local command="${1:-}"
  shift || true

  # Emit the documented workflow command before dispatch. Keeping it outside
  # cmd_build is important because cmd_metadata captures cmd_build's stdout as
  # the built store path.
  if [[ "$command" == "build" || "$command" == "metadata" ]]; then
    if [[ -n "${ATTIC_TOKEN:-}" ]]; then
      validate_attic_token "$ATTIC_TOKEN" || return
      if [[ -n "${GITHUB_ACTIONS:-}" ]]; then
        printf '::add-mask::%s\n' "$ATTIC_TOKEN"
      fi
    fi
  fi

  case "$command" in
  build)
    cmd_build "$@"
    ;;
  eval)
    cmd_eval "$@"
    ;;
  stats)
    cmd_stats "$@"
    ;;
  metadata)
    cmd_metadata "$@"
    ;;
  comment)
    cmd_comment "$@"
    ;;
  -h | --help | "")
    usage
    [[ -z "$command" ]] && exit 1
    exit 0
    ;;
  *)
    error "Unknown command: $command"
    usage
    exit 1
    ;;
  esac
}

main "$@"
