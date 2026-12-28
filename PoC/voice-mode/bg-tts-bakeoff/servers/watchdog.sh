#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# The bake-off's GPU watchdog (preregistration.md § Where it runs, main-manager's terms of
# 2026-12-01). Runs on the speech GPU executor only while one bake-off GPU container is up.
# Every 2 s it reads the shared card's used memory; above the limit (22 GB by default) it stops
# the bake-off container, which is the only thing it ever touches, then writes a line saying so
# and exits. It stops it the same way when the host's available memory (MemAvailable) falls below
# a floor (16 GiB by default; voice-mgr's host-RAM guard of 2026-12-01). It never touches any other process or container. It also exits when the container
# is gone, so it doesn't outlive its run.
#   watchdog.sh <container name> <gpu index> [limit MiB] [log file] [RAM floor MiB]
set -u
name=${1:?container name} gpu=${2:?gpu index} limit=${3:-22528} log=${4:-/dev/stderr} ramfloor=${5:-16384}
case "$name" in bakeoff-*) ;; *)
  echo "watchdog: refusing a container not named bakeoff-*: $name" >&2
  exit 2
  ;;
esac
peak=0
while docker inspect -f '{{.State.Running}}' "$name" 2>/dev/null | grep -q true; do
  used=$(nvidia-smi --query-gpu=memory.used --format=csv,noheader,nounits -i "$gpu" | tr -d ' ')
  [ "${used:-0}" -gt "$peak" ] && peak=$used
  if [ "${used:-0}" -gt "$limit" ]; then
    echo "$(date -u +%FT%TZ) TRIP gpu$gpu used ${used} MiB > ${limit} MiB: stopping $name" >>"$log"
    docker stop -t 5 "$name" >/dev/null
    exit 3
  fi
  avail=$(awk '/^MemAvailable:/ {print int($2/1024)}' /proc/meminfo)
  if [ "${avail:-0}" -lt "$ramfloor" ]; then
    echo "$(date -u +%FT%TZ) TRIP host MemAvailable ${avail} MiB < ${ramfloor} MiB: stopping $name" >>"$log"
    docker stop -t 5 "$name" >/dev/null
    exit 4
  fi
  sleep 2
done
echo "$(date -u +%FT%TZ) END $name gone; card peak ${peak} MiB" >>"$log"
