#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Minimal reproducer for the AgentHarborFS-FUSE HostFs + passthrough
# cross-process EIO race documented in
# `docs/contributors/how-to-debug-fuse-passthrough.md`.
#
# Same workload as `crates/agentharborfs-fuse-host/tests/daemon_passthrough_tests.rs`
# but driven from shell so each `cat` can be wrapped in `strace` for
# kernel-side debugging.
#
# Prerequisites:
#   1. AgentHarborFS snapshots daemon running with passthrough enabled:
#        touch /tmp/ah-fuse-enable-passthrough
#        sudo scripts/stop-ah-fs-snapshots-daemon.sh
#        sudo scripts/start-ah-fs-snapshots-daemon.sh
#   2. A daemon-mounted HostFs FUSE at $1 (default /tmp/repro-mount):
#        daemonctl fuse mount --backstore hostfs \
#            --hostfs-root /tmp/repro-backing \
#            --mount-point /tmp/repro-mount --allow-other
#
# Usage:
#   ah-fuse-passthrough-repro.sh [MOUNT_POINT] [PROCS] [ITERS]
#
# Strategy:
#   PROCS subprocesses, each ITERS iterations.  Per iteration:
#     1. printf > $own         # CREATE + WRITE + RELEASE
#     2. got=$(cat $own)       # OPEN + READ + CLOSE (self-read)
#     3. poll for $sibling     # busy-wait for proc (P+1)%PROCS's
#                              #   previous-iter file (cross-process visibility)
#     4. sib_got=$(cat $sibling) # OPEN + READ + CLOSE (sibling-read)
#
# Each cat is wrapped in strace, and the strace log is kept ONLY for
# the failing iteration.  That gives the next-step debugger a direct
# syscall trace of the failing path (the EIO surfaces at `openat(2)`).

set -u

MOUNT="${1:-/tmp/repro-mount}"
PROCS="${2:-32}"
ITERS="${3:-50}"

if [[ ! -d "$MOUNT/branches/0000000000000000" ]]; then
  echo "ERROR: $MOUNT/branches/0000000000000000 not found." >&2
  echo "       Mount the daemon FUSE first (see comment header)." >&2
  exit 1
fi

DEPS="$MOUNT/branches/0000000000000000/subproc_deps_repro"
mkdir -p "$DEPS"
rm -f "$DEPS"/*.dat 2>/dev/null || true
rm -f /tmp/ah-fuse-repro-fail.log /tmp/ah-fuse-repro-strace-*.log

for p in $(seq 0 $((PROCS - 1))); do
  (
    set -u
    for i in $(seq 0 $((ITERS - 1))); do
      own="$DEPS/p${p}_i${i}.dat"
      expected="p${p}i${i}"
      printf '%s' "$expected" >"$own"
      got=$(strace -o "/tmp/ah-fuse-repro-strace-self_p${p}_i${i}.log" \
        -e trace=openat,read,close,pread64,statx,fstat \
        cat "$own" 2>&1)
      if [[ "$got" != "$expected" ]]; then
        printf 'SELF p%d i%d: got=%q want=%q\n' "$p" "$i" "$got" "$expected" \
          >>/tmp/ah-fuse-repro-fail.log
        cp "/tmp/ah-fuse-repro-strace-self_p${p}_i${i}.log" \
          "/tmp/ah-fuse-repro-strace-FAIL_self_p${p}_i${i}.log"
        exit 11
      fi
      rm -f "/tmp/ah-fuse-repro-strace-self_p${p}_i${i}.log"

      if [[ "$i" -gt 0 ]]; then
        sib_p=$(((p + 1) % PROCS))
        sib_i=$((i - 1))
        sib="$DEPS/p${sib_p}_i${sib_i}.dat"
        sib_expected="p${sib_p}i${sib_i}"
        deadline=$(($(date +%s) + 10))
        while [[ ! -e "$sib" ]]; do
          if [[ "$(date +%s)" -ge "$deadline" ]]; then
            printf 'SIBNA p%d i%d: %s never appeared\n' "$p" "$i" "$sib" \
              >>/tmp/ah-fuse-repro-fail.log
            exit 12
          fi
          :
        done
        sib_got=$(strace -o "/tmp/ah-fuse-repro-strace-sib_p${p}_i${i}.log" \
          -e trace=openat,read,close,pread64,statx,fstat \
          cat "$sib" 2>&1)
        if [[ "$sib_got" != "$sib_expected" ]]; then
          printf 'SIB p%d i%d: %s got=%q want=%q\n' "$p" "$i" "$sib" \
            "$sib_got" "$sib_expected" >>/tmp/ah-fuse-repro-fail.log
          cp "/tmp/ah-fuse-repro-strace-sib_p${p}_i${i}.log" \
            "/tmp/ah-fuse-repro-strace-FAIL_sib_p${p}_i${i}.log"
          exit 13
        fi
        rm -f "/tmp/ah-fuse-repro-strace-sib_p${p}_i${i}.log"
      fi
    done
  ) &
done

# `wait` (no args) waits for all currently-running shell children
wait

if [[ -s /tmp/ah-fuse-repro-fail.log ]]; then
  echo "FAIL — $(wc -l </tmp/ah-fuse-repro-fail.log) records" >&2
  echo >&2
  awk '{print $1}' /tmp/ah-fuse-repro-fail.log | sort | uniq -c >&2
  echo >&2
  echo "Failure log: /tmp/ah-fuse-repro-fail.log" >&2
  echo "strace logs of failing iters: /tmp/ah-fuse-repro-strace-FAIL_*.log" >&2
  exit 1
fi

echo "OK — $PROCS procs × $ITERS iters, no failures"
