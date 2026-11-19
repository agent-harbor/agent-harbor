#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Stage the cargo-built macOS CLI binaries where the Electron packager reads them.
#
# `electron-builder.yml` sources the bundle's `Contents/Resources/cli` from
# `target/<triple>/release/`, and `build-ai-agents-darwin` already copies the Nix
# agent binaries into that same directory — it is the bundle's staging area, not
# a cargo output path. Those two used to coincide, so the `build-cli-darwin-*`
# recipes could point straight at cargo's output. The devshell then relocated the
# build directory via CARGO_TARGET_DIR and they stopped coinciding.
#
# Nothing complained. `fix-macos-nix-refs.sh` warns and skips a binary it cannot
# find, and electron-builder silently drops an `extraResources` entry whose
# source is missing (the config relies on that to let both architectures' entries
# coexist). So the CLI simply vanished from the app bundle while every step
# reported success — a shipped `Agent Harbor.app` with no `ah` in it.
#
# This script closes that gap: it copies each binary from wherever cargo actually
# wrote it into the staging directory, repairs the /nix/store dylib references on
# the staged copy, and fails loudly if a binary is missing rather than leaving the
# omission to be discovered at runtime.
#
# Usage:
#   ./scripts/stage-darwin-cli-binaries.sh <target-triple>

set -euo pipefail

readonly SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
readonly REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"

if [[ $# -ne 1 ]]; then
  echo "Usage: $0 <target-triple>" >&2
  exit 1
fi

readonly TRIPLE="$1"
readonly TARGET_ROOT="${CARGO_TARGET_DIR:-$REPO_ROOT/target}"
readonly SOURCE_DIR="$TARGET_ROOT/$TRIPLE/release"
readonly STAGE_DIR="$REPO_ROOT/target/$TRIPLE/release"

# Keep in step with the `--package` lists in the `build-cli-darwin-*` recipes and
# with the `cli/` entries in electron-app/electron-builder.yml.
# ah-background is the Background Process (tray icon, global shortcuts);
# afterPack.cjs moves it into Contents/Library/LoginItems. Dropping it is the
# same silent loss as dropping `ah`: an app with no tray and no hotkeys.
# oq is the bundled Org query/schema CLI `ah` names in AH_OQ_BIN, built by
# scripts/build-oq-from-cargo-lock.py at Cargo.lock's org-query pin.
# ah-mcp-connector is the built-in SaaS connector server, which the Connector
# Tool Gateway starts only from beside `ah` (decision S,
# specs/Department-SaaS-Connectors.md § The connector server).
readonly BINARIES=(ah ah-background ah-fs-snapshots-daemon ah-mcp-connector llm-api-proxy oq)

missing=()
for binary in "${BINARIES[@]}"; do
  [[ -f "$SOURCE_DIR/$binary" ]] || missing+=("$binary")
done

if [[ ${#missing[@]} -gt 0 ]]; then
  echo "Error: cargo produced no ${missing[*]} for $TRIPLE." >&2
  echo "  Looked in: $SOURCE_DIR" >&2
  if [[ -n "${CARGO_TARGET_DIR:-}" ]]; then
    echo "  (CARGO_TARGET_DIR=$CARGO_TARGET_DIR)" >&2
  fi
  echo "  Build them first:" >&2
  echo "    cargo build --release --target $TRIPLE \\" >&2
  echo "      --package ah-cli --package ah-fs-snapshots-daemon --package llm-api-proxy \\" >&2
  echo "      --package ah-mcp-connector" >&2
  echo "    cargo build --release --target $TRIPLE --package ah-background" >&2
  echo "  (ah-background on its own, so it does not link ONNX Runtime; see the" >&2
  echo "  build-cli-darwin-* recipes in the Justfile)" >&2
  echo "    python3 scripts/build-oq-from-cargo-lock.py --target $TRIPLE" >&2
  exit 1
fi

mkdir -p "$STAGE_DIR"

staged=()
for binary in "${BINARIES[@]}"; do
  src="$SOURCE_DIR/$binary"
  dest="$STAGE_DIR/$binary"
  # With CARGO_TARGET_DIR unset the two paths are the same file; copying would
  # truncate it. Repair it in place instead.
  if [[ "$src" != "$dest" ]]; then
    cp -f "$src" "$dest"
    # cargo's output is read-only often enough that a second staging run would
    # fail on the copy; make the staged binary writable and executable.
    chmod +wx "$dest"
  fi
  staged+=("$dest")
done

"$SCRIPT_DIR/fix-macos-nix-refs.sh" "${staged[@]}"

echo "Staged CLI binaries for $TRIPLE:"
for dest in "${staged[@]}"; do
  echo "  ${dest#"$REPO_ROOT"/}"
done
