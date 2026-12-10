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
# can't be repurposed for arbitrary privileged writes or for probes that
# read kernel or user memory (validate_definition).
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

# Kernel functions a probe may target. Extend conservatively if you need to
# probe additional functions for a specific investigation: the helper runs as
# root without a password (scripts/manage-bpf-debug-sudoers.sh).
ALLOWED_SYMBOLS=(
  fuse_passthrough_read_iter fuse_passthrough_write_iter fuse_passthrough_open
  fuse_backing_open fuse_backing_close fuse_backing_get fuse_backing_put
  fuse_backing_free fuse_finish_open fuse_open_common fuse_do_open fuse_open
  fuse_file_io_open fuse_file_io_release fuse_file_cached_io_open
  fuse_inode_uncached_io_start fuse_inode_uncached_io_end make_bad_inode
)

# Validate a kprobe DEFINITION (the line written to kprobe_events) for the
# probe NAME. The whole line must have the form
#
#   r:NAME SYMBOL [FETCHARG ...]   or   p:NAME SYMBOL [FETCHARG ...]
#
# with SYMBOL exactly one of ALLOWED_SYMBOLS (no offset, module or address)
# and each FETCHARG one of $retval (return probes only), $arg1..$arg9 or
# $comm, optionally named (`ret=$retval`) and typed with an integer type
# (`:u32`, `:s64`, `:x16`, ...). Memory dereferences (`+0(%di)`), symbols
# (`@sym`), registers and string types are refused: they would let the probe
# read any kernel or user memory as root. Syntax:
# https://docs.kernel.org/trace/kprobetrace.html
validate_definition() {
  local name="$1" def="$2"
  local -a words
  local word symbol ok fetch count=0
  if [[ ! "$def" =~ ^[A-Za-z0-9_:=\$\ ]+$ ]]; then
    echo "ERROR: definition may contain only letters, digits and _ : = \$ and spaces: $def" >&2
    exit 64
  fi
  read -r -a words <<<"$def"
  if [[ ${#words[@]} -lt 2 || "${words[0]}" != "r:$name" && "${words[0]}" != "p:$name" ]]; then
    echo "ERROR: definition must start with 'r:$name ' or 'p:$name ': $def" >&2
    exit 64
  fi
  symbol="${words[1]}"
  ok=0
  for word in "${ALLOWED_SYMBOLS[@]}"; do
    [[ "$symbol" == "$word" ]] && ok=1
  done
  if [[ $ok -ne 1 ]]; then
    echo "ERROR: definition does not probe an allowed symbol." >&2
    echo "       Allowed: ${ALLOWED_SYMBOLS[*]}" >&2
    echo "       Got: $symbol" >&2
    exit 64
  fi
  # shellcheck disable=SC2016 # the patterns match the literal text `$comm`, `$retval`.
  for fetch in "${words[@]:2}"; do
    count=$((count + 1))
    if [[ $count -gt 8 ]]; then
      echo "ERROR: at most 8 fetch arguments are allowed: $def" >&2
      exit 64
    fi
    if [[ ! "$fetch" =~ ^([A-Za-z_][A-Za-z0-9_]{0,31}=)?(\$retval|\$arg[1-9]|\$comm)(:(u|s|x)(8|16|32|64))?$ ]]; then
      echo "ERROR: fetch argument '$fetch' is not one of \$retval, \$arg1..\$arg9 or \$comm (optionally NAME= and an integer :type)." >&2
      exit 64
    fi
    if [[ "$fetch" == *'$comm:'* ]]; then
      echo "ERROR: \$comm takes no type: $fetch" >&2
      exit 64
    fi
    if [[ "$fetch" == *'$retval'* && "${words[0]}" != r:* ]]; then
      echo "ERROR: \$retval is available to return probes (r:) only: $fetch" >&2
      exit 64
    fi
  done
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
  validate_definition "$NAME" "$DEF"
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
