#!/usr/bin/env sh
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Normalize a distro-provided fuse.conf without assuming how the distro spells
# its commented default. Keep comments and unrelated policy intact, remove every
# active user_allow_other directive, then append one canonical directive. The
# in-place copy preserves the existing file's owner, mode, and inode.
set -eu

fuse_conf=${1:-/etc/fuse.conf}
fuse_conf_dir=$(dirname -- "$fuse_conf")
mkdir -p -- "$fuse_conf_dir"
touch -- "$fuse_conf"

temporary=$(mktemp "${fuse_conf}.ah-normalize.XXXXXX")
cleanup() {
  rm -f -- "$temporary"
}
trap cleanup EXIT HUP INT TERM

LC_ALL=C awk '
  function is_active_user_allow_other(line, trimmed) {
    trimmed = line
    sub(/^[[:space:]]*/, "", trimmed)
    return trimmed !~ /^#/ && \
      (trimmed == "user_allow_other" || trimmed ~ /^user_allow_other[[:space:]]/)
  }

  !is_active_user_allow_other($0) { print }
  END { print "user_allow_other" }
' "$fuse_conf" >"$temporary"

cat -- "$temporary" >"$fuse_conf"
rm -f -- "$temporary"
trap - EXIT HUP INT TERM
