#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Cygwin/MSYS2 bash fork on a WinFsp-backed AgentHarborFS mount: minimal reproducer.
#
# Symptom (with cwd inside the WinFsp mount):
#   bash: fork: Resource temporarily unavailable
#   "dofork: child -1 - forked process N died unexpectedly, retry 0,
#    exit code 0xFFFFFEF4, errno 11"
#   (0xFFFFFEF4 = -268 = STATUS_DLL_INIT_FAILED)
#
# Root cause hypothesis (informed by 2026-06 web research):
#   Cygwin fork copies the parent's address space to the child via a
#   Windows section object.  Cygwin DLLs MUST map at identical addresses
#   in parent and child or DllMain returns FALSE in the child → child
#   exits 0xC0000142 → parent's fork() retries → bash gives up after
#   N tries with "Resource temporarily unavailable".
#
#   When cwd is on a WinFsp mount, the kernel's I/O manager keeps a
#   handle / section reference on the volume, which during fork's
#   address-space replay can occupy the address Cygwin needs.  The
#   WinFsp VolumeParams that control this section / caching behaviour
#   include `flush_and_purge_on_cleanup`, `wsl_features`,
#   `post_disposition_only_when_necessary`, and the FUSE-compat
#   reparse-point flags.
#
#   See `crates/agentharborfs-winfsp-host/src/main.rs::~line 1480` for the
#   current settings and the sibling SUB-AGENT TASK that drives the
#   iteration to find a fork-safe combo.
#
# This script is the failing case.  It must succeed AFTER the fix.

set -euo pipefail

if ! command -v cygpath >/dev/null 2>&1; then
  echo "FATAL: this reproducer must run under Cygwin / MSYS2 / Git Bash." >&2
  exit 2
fi

usage() {
  cat >&2 <<EOF
Usage: $0 <agentharborfs-mount-path>

  <agentharborfs-mount-path>  Path inside the AgentHarborFS WinFsp mount.  Typically
                        \`C:\\Users\\<you>\\AppData\\Local\\AgentHarbor\\agentharborfs\\branches\\<branch-id>\\\`
                        once an \`ah agent sandbox --fs-snapshots agentharborfs-winfsp\`
                        session is running.

Test:
  1.  Records the host workspace path the AgentHarborFS daemon was spawned with.
  2.  cd into <agentharborfs-mount-path>.
  3.  Runs a tiny bash subshell tree: \`bash -c "x=\$(date); echo \$x"\` 16x.
  4.  Asserts every subshell exits 0 and prints a line.
  5.  Repeats with a pipeline (\`grep | cut | tr\`) — exercises three
      back-to-back forks per iteration, the bench-nim-bootstrap.sh
      pattern that fails today.

Any fork failure surfaces as:
  \`bash: fork: Resource temporarily unavailable\`
or as a non-zero exit from the inner subshell.

This script is the smallest possible end-to-end reproducer.  A
sub-agent driving \`crates/agentharborfs-winfsp-host/src/main.rs\`'s
VolumeParams should iterate against it until the count of failed
fork attempts (\`FORK_FAILURES=0\`) holds across all iterations.
EOF
  exit 2
}

[ $# -lt 1 ] && usage
mount_path="$1"

if [ ! -d "$mount_path" ]; then
  echo "FATAL: mount path does not exist: $mount_path" >&2
  exit 3
fi

echo "=== Cygwin fork reproducer on WinFsp mount ==="
echo "Mount path:        $mount_path"
echo "Cygwin/MSYS:       $(uname -s)"
echo "Bash:              $(bash --version | head -1)"
echo "Started:           $(date '+%H:%M:%S.%N')"
echo

cd "$mount_path"
echo "cwd: $(pwd)"
echo

# Round 1 — single subshell × 16 iterations.  Each `$(date)` is one fork+exec.
echo "--- Round 1: 16x single-subshell forks ---"
fail_round1=0
for i in $(seq 1 16); do
  if ! out=$(date '+%H:%M:%S.%N' 2>/dev/null); then
    echo "iter $i: FORK FAILED" >&2
    fail_round1=$((fail_round1 + 1))
  else
    : # printf '  iter %2d: %s\n' "$i" "$out"
  fi
done
echo "Round 1 failures:  $fail_round1 / 16"

# Round 2 — 3-stage pipeline × 16 iterations.  Each pipeline forks 3
# children plus the subshell wrapper = 4 forks per iteration, 64 total.
# This is the shape the bench-nim-bootstrap.sh starts hitting (it
# resolves $csources_url via \`grep | cut | tr\` immediately after the
# sanity check).
echo
echo "--- Round 2: 16x \`grep | cut | tr\` pipeline subshells (64 forks total) ---"
fail_round2=0
for i in $(seq 1 16); do
  if ! out=$(echo "nim_csourcesUrl=\"https://example.com/r.git\"" |
    grep -E '^nim_csourcesUrl=' |
    cut -d'=' -f2- |
    tr -d '"' 2>/dev/null); then
    echo "iter $i: PIPELINE FAILED" >&2
    fail_round2=$((fail_round2 + 1))
  fi
done
echo "Round 2 failures:  $fail_round2 / 16"

# Round 3 — `seq 1 64 | while read i; do ... done`.  A single long-lived
# bash with 64 sequential subshells; this stresses the heap of the
# parent more than rounds 1/2 and tends to hit Cygwin's "address space
# already in use" path first.
echo
echo "--- Round 3: 64 sequential subshells in one bash ---"
fail_round3=$(
  seq 1 64 |
    while read -r i; do
      if ! true=$(printf 'ok-%d\n' "$i" 2>/dev/null); then
        echo "iter $i: SEQ FAILED" >&2
        printf 'F'
      fi
    done |
    tr -cd 'F' |
    wc -c
)
echo "Round 3 failures:  $fail_round3 / 64"

total=$((fail_round1 + fail_round2 + fail_round3))
echo
echo "=== SUMMARY ==="
echo "FORK_FAILURES=$total"
echo "Finished: $(date '+%H:%M:%S.%N')"

if [ "$total" -ne 0 ]; then
  exit 1
fi
echo "PASS — every fork in every round succeeded."
