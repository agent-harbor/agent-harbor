#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Builds the counter against several crossterm sources and drives each with a
# 4096-key burst. Needs cargo and python3; builds in a temporary directory.
#
#   crossterm 0.28.1 (crates.io)                 fails
#   crossterm 0.29.0 (crates.io)                 fails
#   crossterm 0.29.0 with `use-dev-tty`          passes (poll(2) source)
#   PR #1195 head (neoliv/crossterm 6dc006c)     passes
set -uo pipefail
here=$(cd "$(dirname "$0")" && pwd)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
export CARGO_TARGET_DIR="$work/target"

run() { # <label> <crossterm dependency line>
  local label=$1 dep=$2
  local dir="$work/$label"
  mkdir -p "$dir/src"
  cp "$here/src/main.rs" "$dir/src/"
  cat >"$dir/Cargo.toml" <<EOF
[package]
name = "burst-counter"
version = "0.1.0"
edition = "2021"

[dependencies]
$dep

[workspace]
EOF
  if ! cargo build -q --manifest-path "$dir/Cargo.toml" 2>"$dir/build.log"; then
    echo "== $label: build failed"
    tail -5 "$dir/build.log"
    return
  fi
  echo "== $label"
  if python3 "$here/drive.py" "$CARGO_TARGET_DIR/debug/burst-counter"; then
    echo "   PASS"
  else
    echo "   FAIL: the rest of the burst waited for the next key"
  fi
}

run crossterm-0.28.1 'crossterm = "=0.28.1"'
run crossterm-0.29.0 'crossterm = "=0.29.0"'
run crossterm-0.29.0-use-dev-tty 'crossterm = { version = "=0.29.0", features = ["use-dev-tty"] }'
run pr-1195 'crossterm = { git = "https://github.com/neoliv/crossterm", rev = "6dc006c338904700f0824824e8d30580cd20cc38" }'
