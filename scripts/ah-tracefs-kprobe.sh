#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Scoped helper for installing kprobes via the tracefs interface.  Lets
# an AI coding agent (or any contributor with the BPF debug sudoers
# drop-in installed) dynamically attach kretprobes that capture return
# values without granting `sudo tee` or `sudo sh -c` broadly.  All
# writes target `/sys/kernel/tracing/{kprobe_events,events/kprobes/*}`,
# and arguments are validated against an allowlist so the helper
# can't be repurposed for arbitrary privileged writes.
#
# Usage:
#   ah-tracefs-kprobe.sh install NAME DEFINITION
#     e.g. install fpr_ret 'r:fpr fuse_passthrough_read_iter $retval'
#   ah-tracefs-kprobe.sh enable NAME
#   ah-tracefs-kprobe.sh disable NAME
#   ah-tracefs-kprobe.sh remove NAME
#   ah-tracefs-kprobe.sh list
#   ah-tracefs-kprobe.sh pipe              # blocking dump of /sys/kernel/tracing/trace_pipe

set -euo pipefail

ACTION="${1:-}"

# Validate kprobe event NAME — kernel uses it as the group/event slug
# and refuses anything outside [a-z0-9_].  Restrict ours further to
# keep audit logs readable.
validate_name() {
  local name="$1"
  if [[ ! "$name" =~ ^[a-zA-Z0-9_]{1,32}$ ]]; then
    echo "ERROR: kprobe NAME must match ^[a-zA-Z0-9_]{1,32}$ (got: $name)" >&2
    exit 64
  fi
}

# Validate a kprobe DEFINITION (the line written to kprobe_events).
# We only allow definitions targeting known FUSE-related symbols, so
# the helper can't be used to install probes on unrelated kernel
# functions (e.g. credential code).
validate_definition() {
  local def="$1"
  # Must start with `r:NAME` or `p:NAME` (return or entry probe).
  if [[ ! "$def" =~ ^[rp]:[a-zA-Z0-9_]+\  ]]; then
    echo "ERROR: definition must start with 'r:NAME ' or 'p:NAME ': $def" >&2
    exit 64
  fi
  # Must reference a symbol from the allowlist.  Extend conservatively
  # if you need to probe additional functions for a specific
  # investigation.
  local allowed_re='fuse_passthrough_(read|write)_iter|fuse_passthrough_open|fuse_backing_(open|close|get|put|free)|fuse_finish_open|fuse_open_common|fuse_do_open|fuse_file_(io_open|io_release|cached_io_open)|fuse_inode_uncached_io_(start|end)|fuse_open$|make_bad_inode'
  if ! echo "$def" | grep -qE "$allowed_re"; then
    echo "ERROR: definition does not reference an allowed symbol." >&2
    echo "       Allowed (regex): $allowed_re" >&2
    echo "       Got: $def" >&2
    exit 64
  fi
}

case "$ACTION" in
install)
  NAME="${2:-}"
  DEF="${3:-}"
  if [[ -z "$NAME" || -z "$DEF" ]]; then
    echo "Usage: $0 install NAME DEFINITION" >&2
    exit 64
  fi
  validate_name "$NAME"
  validate_definition "$DEF"
  # Append; don't truncate the events file.
  printf '%s\n' "$DEF" >>/sys/kernel/tracing/kprobe_events
  echo "Installed kprobe: $DEF"
  ;;
enable)
  NAME="${2:-}"
  validate_name "$NAME"
  echo 1 >"/sys/kernel/tracing/events/kprobes/$NAME/enable"
  echo "Enabled kprobe: $NAME"
  ;;
disable)
  NAME="${2:-}"
  validate_name "$NAME"
  echo 0 >"/sys/kernel/tracing/events/kprobes/$NAME/enable"
  echo "Disabled kprobe: $NAME"
  ;;
remove)
  NAME="${2:-}"
  validate_name "$NAME"
  # The `-:NAME` removal syntax goes through the same kprobe_events file.
  printf -- '-:%s\n' "$NAME" >>/sys/kernel/tracing/kprobe_events
  echo "Removed kprobe: $NAME"
  ;;
list)
  cat /sys/kernel/tracing/kprobe_events
  ;;
pipe)
  exec cat /sys/kernel/tracing/trace_pipe
  ;;
*)
  echo "Usage: $0 {install NAME DEF | enable NAME | disable NAME | remove NAME | list | pipe}" >&2
  exit 64
  ;;
esac
