#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Collect Nix store garbage on a CI runner only when the store is short of
# space.
#
# Usage:
#   scripts/ci-reclaim-nix-store.sh [--min-free-gib N] [--generations-older-than AGE]
#
# Below N GiB free on the store's filesystem (default 15), this runs
# `nix-collect-garbage --delete-older-than AGE` (default 2d). With enough
# space it collects nothing.
#
# Why not collect unconditionally, as every workflow used to: the bare-metal
# runners share their host's /nix/store and daemon, and the GARM guests are
# meant to (infra PM2, NIX_REMOTE=daemon; lost at the central-GARM cutover,
# see metacraft-pm issues/2026-10-17-central-garm-linux-runners-lost-the-
# shared-host-build-stores.md). The daemon accepts garbage collection from
# any client. So each job's "local" GC was a full walk of the host's
# whole store (~400k paths on high-mem-server), run by the daemon as root at
# normal priority. Nix lets one collector hold the GC lock at a time, so
# concurrent jobs queued behind each other in this step, and every pass also
# deleted the dead outputs other jobs had just built: the v0.6.12 release
# rebuilt a musl `ah` for 4h22m that a previous attempt had built hours
# earlier. The hosts already manage the shared store themselves -- a weekly
# GC at idle I/O priority plus the daemon's min-free/max-free floor (infra:
# machines/server/high-mem-server/configuration.nix and
# services/garm-incus-runners.nix) -- so a job only needs to step in when the
# disk really is low.
#
# `--delete-older-than` ages out profile generations only; the collection
# that follows removes every unreferenced store path regardless of age
# (https://nix.dev/manual/nix/stable/command-ref/nix-collect-garbage).
#
# A failed collection is reported and does not fail the job, as before: the
# job can still succeed on the space it has.

set -euo pipefail

min_free_gib=15
generations_older_than=2d

usage() {
  sed -n '8,9p' "${BASH_SOURCE[0]}" | sed 's/^# //' >&2
}

while [[ $# -gt 0 ]]; do
  case "$1" in
  --min-free-gib)
    [[ $# -ge 2 && "$2" =~ ^[0-9]+$ ]] || {
      echo "ci-reclaim-nix-store: --min-free-gib needs a whole number of GiB" >&2
      usage
      exit 2
    }
    min_free_gib="$2"
    shift 2
    ;;
  --generations-older-than)
    # nix-collect-garbage takes a period such as 12h or 2d.
    [[ $# -ge 2 && "$2" =~ ^[0-9]+[dhm]$ ]] || {
      echo "ci-reclaim-nix-store: --generations-older-than needs a period such as 12h or 2d" >&2
      usage
      exit 2
    }
    generations_older_than="$2"
    shift 2
    ;;
  -h | --help)
    usage
    exit 0
    ;;
  *)
    echo "ci-reclaim-nix-store: unknown argument: $1" >&2
    usage
    exit 2
    ;;
  esac
done

store_fs=/nix
[[ -d "$store_fs" ]] || store_fs=/

# Free KiB on the store's filesystem, or empty when df cannot say. (`|| true`:
# under pipefail a failing df would otherwise abort the script here, before
# the unreadable case below can collect.)
free_kib() {
  df -Pk "$store_fs" 2>/dev/null | awk 'NR == 2 && $4 ~ /^[0-9]+$/ { print $4 }' || true
}

free="$(free_kib)"
threshold_kib=$((min_free_gib * 1024 * 1024))

if [[ -n "$free" && "$free" -ge "$threshold_kib" ]]; then
  echo "ci-reclaim-nix-store: $((free / 1024 / 1024)) GiB free on ${store_fs} (threshold ${min_free_gib} GiB); collecting nothing, the host manages its shared store"
  exit 0
fi

if [[ -z "$free" ]]; then
  # Without a reading, err towards the old behaviour rather than risk the
  # job running out of space.
  echo "ci-reclaim-nix-store: could not read free space on ${store_fs}; collecting garbage" >&2
else
  echo "ci-reclaim-nix-store: $((free / 1024 / 1024)) GiB free on ${store_fs}, below ${min_free_gib} GiB; collecting garbage"
fi

if ! nix-collect-garbage --delete-older-than "$generations_older_than"; then
  echo "ci-reclaim-nix-store: warning: nix-collect-garbage failed; continuing with the space available" >&2
fi
