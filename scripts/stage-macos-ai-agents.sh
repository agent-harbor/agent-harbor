#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Stage the AI agent executables the macOS app bundle ships in
# Contents/Resources/cli/ (specs/Packaging.md § Package Components and the
# bundle layout under "macOS"), from an `ai-coding-agents` Nix output.
#
# Usage:
#   scripts/stage-macos-ai-agents.sh <ai-coding-agents-out> <target-dir>
#
# `build-ai-agents-darwin` (Justfile) runs this with the output of
# `nix build .#ai-coding-agents` and `target/<triple>/release`, where
# electron-app/electron-builder.yml picks the files up.
#
# Why this is not a plain `cp bin/*`: in the Nix package, `bin/codex` is a
# `makeBinaryWrapper` executable. It is a tiny C program that prefixes PATH
# with the store's ripgrep and then execv()s an absolute
# /nix/store/...-codex-<v>/bin/.codex-wrapped, so a copy of it cannot run on a
# Mac without Nix (resolved issue, in git history: issues/2026-11-20-the-
# macos-app-bundles-a-codex-wrapper-that-execs-a-nix-store-path.org).
# `.codex-wrapped` is the executable it
# wraps: for the prebuilt entry (`mkCodexVersionEntry`,
# nix/package-sets/tools.nix) it is upstream's release binary, byte for byte,
# and it needs no store path. The bundle therefore ships `.codex-wrapped` as
# `codex`. The wrapper's PATH prefix is not recreated: ripgrep is resolved from
# the user's PATH, as with upstream's own standalone release binary. This is
# the same convention `codex-portable` (nix/packages.nix) uses for the Linux
# packages.
#
# Since 0.143.0 codex spawns `codex-code-mode-host` from the directory of its
# own executable to serve Code Mode, so it is staged beside `codex`.
#
# Each staged file is checked before it is accepted, so a change to the Nix
# packaging cannot silently ship a store-bound executable again:
#   - `codex` and `codex-code-mode-host` must contain no Nix store path (a
#     /nix/store/<hash>-<name> string; a bare /nix/store literal is not one). An
#     exec target is a string in the data segment, which the Mach-O
#     load-command checks (fix-macos-nix-refs.sh, verify-macos-bundle-deps.sh)
#     do not see.
#   - `codex-acp` must not be a Nix wrapper (a `makeCWrapper` binary or a
#     script). It is a Nix-built executable whose remaining /nix/store
#     references are its dylib load commands, which fix-macos-nix-refs.sh
#     rewrites after staging (on Linux, the ELF interpreter and RUNPATH).
#   - `claude-code-acp` is a Node.js program behind a Nix shell wrapper and is
#     not yet portable; it is staged as before and reported as a warning
#     (issues/2026-11-20-the-macos-app-bundles-a-claude-code-acp-shell-wrapper-that-needs-nix.org).
#
# The script runs on Linux too, against the host system's `ai-coding-agents`,
# so tests/macos_release_codex_contract.py can exercise the same copy logic
# where no darwin output can be built.

set -euo pipefail

usage() {
  echo "Usage: $0 <ai-coding-agents-out> <target-dir>" >&2
  exit 2
}

[[ $# -eq 2 ]] || usage
readonly NIX_OUT="$1"
readonly TARGET_DIR="$2"

# Overridable so tests can model store paths under a scratch directory (the
# same convention as scripts/lib/macos-binary-utils.sh).
readonly STORE_DIR="${NIX_STORE:-/nix/store}"

if [[ ! -d "$NIX_OUT/bin" ]]; then
  echo "Error: $NIX_OUT/bin does not exist (expected an ai-coding-agents output)" >&2
  exit 1
fi

# The executable a Nix `wrapProgram` wrapper at bin/<name> runs, or bin/<name>
# itself when the package does not wrap it. makeWrapper and makeBinaryWrapper
# both move the wrapped program to bin/.<name>-wrapped
# (https://nixos.org/manual/nixpkgs/stable/#fun-wrapProgram).
real_executable() {
  local name="$1"
  if [[ -e "$NIX_OUT/bin/.$name-wrapped" ]]; then
    printf '%s' "$NIX_OUT/bin/.$name-wrapped"
  else
    printf '%s' "$NIX_OUT/bin/$name"
  fi
}

# True when the file is a Nix wrapper: makeBinaryWrapper embeds its own
# generating `makeCWrapper` command line as a string, and makeWrapper writes a
# shell script.
is_nix_wrapper() {
  local file="$1"
  [[ "$(head -c 2 "$file")" == "#!" ]] && return 0
  grep -aq 'makeCWrapper' "$file"
}

# A store object's path is `<store>/<32-character Nix base32 hash>-<name>`
# (https://nixos.org/manual/nix/stable/protocols/store-path.html; the base32
# alphabet has no e, o, t or u). Matching the bare prefix `<store>/` is not
# enough: upstream's codex binary carries the string literal `/nix/store` next
# to `/mnt/c/Windows/System32` and other path literals in its read-only data,
# and adjacent literals read as `/nix/store/mnt/c/Windows/System32...`, which is
# no store path and no exec target (release dry run 44868948987, Build macOS
# app, failed on exactly that). A store-bound executable carries a hashed path.
store_path_regex() {
  # Escape the store directory for use inside an extended regular expression.
  local dir
  dir="$(printf '%s' "$STORE_DIR" | sed 's/[^[:alnum:]_/-]/\\&/g')"
  printf '%s/[0-9a-df-np-sv-z]{32}-' "$dir"
}

contains_store_path() {
  grep -aqE "$(store_path_regex)" "$1"
}

FAILURES=0
fail() {
  echo "Error: $*" >&2
  FAILURES=$((FAILURES + 1))
}

# stage <source> <staged-name>
stage() {
  local source="$1" name="$2"
  if [[ ! -f "$source" ]]; then
    fail "required AI agent executable not found: $source"
    return 0
  fi
  # -L: the output is a symlinkJoin, so copy the file, not the link.
  cp -fL "$source" "$TARGET_DIR/$name"
  chmod u+w,+x "$TARGET_DIR/$name"
  echo "  Copied $source -> $TARGET_DIR/$name"
}

mkdir -p "$TARGET_DIR"

stage "$(real_executable codex)" codex
stage "$NIX_OUT/bin/codex-code-mode-host" codex-code-mode-host
stage "$(real_executable codex-acp)" codex-acp
stage "$NIX_OUT/bin/claude-code-acp" claude-code-acp

for name in codex codex-code-mode-host; do
  staged="$TARGET_DIR/$name"
  [[ -f "$staged" ]] || continue
  if contains_store_path "$staged"; then
    fail "$staged contains a $STORE_DIR path, so it cannot run on a Mac without Nix:"
    # Diagnostic only: `|| true` keeps a SIGPIPE from `head` (pipefail) from
    # aborting before the failure summary; the check above already failed.
    grep -aoE "$(store_path_regex)[^[:space:][:cntrl:]'\"]*" "$staged" | sort -u | head -5 | sed 's/^/    /' >&2 || true
  fi
done

if [[ -f "$TARGET_DIR/codex-acp" ]] && is_nix_wrapper "$TARGET_DIR/codex-acp"; then
  fail "$TARGET_DIR/codex-acp is a Nix wrapper, not the executable it wraps"
fi

if [[ -f "$TARGET_DIR/claude-code-acp" ]] && is_nix_wrapper "$TARGET_DIR/claude-code-acp"; then
  echo "Warning: claude-code-acp is a Nix shell wrapper and needs /nix/store at run time" \
    "(issues/2026-11-20-the-macos-app-bundles-a-claude-code-acp-shell-wrapper-that-needs-nix.org)" >&2
fi

if [[ $FAILURES -gt 0 ]]; then
  echo "Error: $FAILURES AI agent staging check(s) failed" >&2
  exit 1
fi
