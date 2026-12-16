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
#
# `claude-code-acp` is the claude-agent-acp adapter, a Node.js program. In the
# Nix output `bin/claude-code-acp` is two nested shell wrappers: the outer one
# sets CLAUDE_CODE_EXECUTABLE to the pinned Claude Code
# (`claude-code-default`, nix/package-sets/tools.nix), the inner one runs the
# store's Node.js on the store's JS tree. The bundle has no Node.js of its own:
# the app's Electron cannot run as Node.js (its RunAsNode fuse is off), the
# target runtime is ah-node (AHE-M3), and until then the adapter runs on the
# `node` on PATH, as on Linux and Windows (operator decisions K1 (a) of
# 2026-11-23 and of 2026-12-16; specs/Packaging.md PKG-AREQ11 and "Bundled AI
# agents"). It ships:
#   cli/claude-code-acp                     a /bin/sh launcher that runs the
#                                           adapter on `node` from PATH, with
#                                           every path relative to itself;
#   cli/claude-code-acp-runtime/launch.mjs  a bootstrap that removes any
#                                           inherited ELECTRON_RUN_AS_NODE and
#                                           imports the adapter;
#   cli/claude-code-acp-runtime/package/    the adapter's npm tree, without
#                                           node_modules/.bin and without the
#                                           SDK's per-platform Claude Code;
#   cli/claude-code-acp-runtime/claude      the executable the wrapper's
#                                           CLAUDE_CODE_EXECUTABLE names (its
#                                           `.claude-wrapped`), so the bundle
#                                           runs the same pinned Claude Code
#                                           as every other packaged adapter.
# Store shebangs in the npm tree (patchShebangs) become `#!/usr/bin/env
# <interpreter>`; any other hashed store path left in the tree, or in the
# launcher, fails the staging.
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

# --- claude-code-acp (K1 (a)) ------------------------------------------------

readonly ACP_LAUNCHER=claude-code-acp
readonly ACP_RUNTIME=claude-code-acp-runtime

# The CLAUDE_CODE_EXECUTABLE that <wrapper> runs the adapter with: walk the
# makeWrapper shell layers from the outside in, as the
# `claude-agent-acp-pinned-claude-code` check (nix/packages.nix) does. A later
# (inner) `export VAR='v'` overrides an earlier one, and `${VAR-'v'}` applies
# only while VAR is unset. Prints nothing when no layer sets it.
claude_code_executable() {
  local layer="$1" value="" set=0 line next depth=0
  local q="'"
  local re_set="^export CLAUDE_CODE_EXECUTABLE=$q([^$q]*)$q\$"
  local re_default="^export CLAUDE_CODE_EXECUTABLE=[$][{]CLAUDE_CODE_EXECUTABLE-$q([^$q]*)$q[}]\$"
  while [[ -f "$layer" && "$(head -c 2 "$layer")" == "#!" && $depth -lt 8 ]]; do
    while IFS= read -r line || [[ -n "$line" ]]; do
      if [[ $line =~ $re_set ]]; then
        value="${BASH_REMATCH[1]}"
        set=1
      elif [[ $line =~ $re_default && $set == 0 ]]; then
        value="${BASH_REMATCH[1]}"
        set=1
      fi
    done <"$layer"
    # The next layer is the program the wrapper execs; the innermost layer
    # execs Node.js, which is no script, and ends the walk.
    next="$(sed -n 's|^exec "\([^"]*\)".*|\1|p' "$layer" | tail -n 1)"
    [[ -n "$next" ]] || break
    layer="$next"
    depth=$((depth + 1))
  done
  if [[ $set == 1 ]]; then
    printf '%s' "$value"
  fi
}

# patchShebangs rewrote the npm tree's `#!/usr/bin/env node` lines to
# `#!<store>/<hash>-nodejs-<v>/bin/node`. Restore the portable form, keeping
# the interpreter's name and any arguments.
unpatch_store_shebang() {
  local file="$1" first tmp
  local re="^#![[:space:]]*$(store_path_regex)[^/[:space:]]*/bin/([^[:space:]]+)(.*)\$"
  IFS= read -r first <"$file" || true
  [[ $first =~ $re ]] || return 0
  tmp="$file.unpatched"
  {
    printf '#!/usr/bin/env %s%s\n' "${BASH_REMATCH[1]}" "${BASH_REMATCH[2]}"
    tail -n +2 "$file"
  } >"$tmp"
  # Write through the original file so its mode is kept.
  cat "$tmp" >"$file"
  rm -f "$tmp"
}

# The launcher. /bin/sh, because the bundle can rely on nothing else. Every
# path is derived from the launcher's own location (symlinks followed), so the
# app works wherever it is installed.
write_acp_launcher() {
  cat >"$1" <<'LAUNCHER'
#!/bin/sh
# claude-code-acp for the Agent Harbor macOS app. Written by
# scripts/stage-macos-ai-agents.sh; specs/Packaging.md, "Bundled AI agents".
#
# Runs the bundled claude-agent-acp adapter (claude-code-acp-runtime/package)
# on the `node` on PATH, and points it at the bundled, pinned Claude Code
# (claude-code-acp-runtime/claude), as the Nix package's wrapper does with
# `--set CLAUDE_CODE_EXECUTABLE`. Every path is relative to this file.
#
# It never runs the app's Electron as Node.js: the app's RunAsNode fuse is off
# (specs/Sensitive-Store-Key-Custody.md, Client hardening), so Electron would
# start the GUI. The adapter's runtime is Agent Harbor's ah-node from AHE-M3;
# until then it is the `node` on PATH, as on Linux and Windows
# (specs/Packaging.md PKG-AREQ11, amended 2026-12-16).
set -eu

# The directory part of a path, without dirname(1).
dir_of() {
  case $1 in
    */*) dir=${1%/*} ;;
    *) dir=. ;;
  esac
  printf '%s\n' "${dir:-/}"
}

self=$0
# Follow symlinks to this file, so that a link to it elsewhere (on PATH, say)
# still finds the bundle.
while [ -L "$self" ]; do
  target=$(readlink "$self")
  case $target in
    /*) self=$target ;;
    *) self=$(dir_of "$self")/$target ;;
  esac
done
cli_dir=$(cd -P "$(dir_of "$self")" && pwd)
contents=$(cd -P "$cli_dir/../.." && pwd)
runtime=$cli_dir/claude-code-acp-runtime

if [ ! -f "$contents/Info.plist" ]; then
  echo "claude-code-acp: no Info.plist in $contents; this launcher runs only from inside Agent Harbor.app" >&2
  exit 127
fi
for required in "$runtime/launch.mjs" "$runtime/claude" "$runtime/package/dist/index.js"; do
  if [ ! -e "$required" ]; then
    echo "claude-code-acp: $required is missing; reinstall Agent Harbor" >&2
    exit 127
  fi
done

CLAUDE_CODE_EXECUTABLE=$runtime/claude
# As the Nix package of the pinned Claude Code sets them: the bundled version
# is the pinned one, so it must not update or reinstall itself.
DISABLE_AUTOUPDATER=1
DISABLE_INSTALLATION_CHECKS=1

# The runtime: `node` on PATH until ah-node ships (AHE-M3).
if ! node=$(command -v node); then
  echo "claude-code-acp: Node.js was not found on PATH. Until Agent Harbor ships its own runtime (ah-node), the bundled claude-code-acp runs on the node on PATH: install Node.js 22.12 or newer (for example, brew install node, or from https://nodejs.org) and make sure node is on PATH." >&2
  exit 127
fi
export CLAUDE_CODE_EXECUTABLE DISABLE_AUTOUPDATER DISABLE_INSTALLATION_CHECKS
exec "$node" "$runtime/launch.mjs" "$@"
LAUNCHER
  chmod 0755 "$1"
}

write_acp_bootstrap() {
  cat >"$1" <<'BOOTSTRAP'
// Bootstrap of the bundled claude-agent-acp adapter. Written by
// scripts/stage-macos-ai-agents.sh; specs/Packaging.md, "Bundled AI agents".
//
// The adapter runs on `node` from PATH (until ah-node, AHE-M3), never on the
// app's Electron. Remove an ELECTRON_RUN_AS_NODE the caller may have exported
// before the adapter runs: everything the adapter starts (Claude Code, and the
// commands Claude Code runs) would inherit it, and an Electron application
// started from such a command would try to run as Node.js instead of opening.
delete process.env.ELECTRON_RUN_AS_NODE;
await import("./package/dist/index.js");
BOOTSTRAP
}

stage_claude_code_acp() {
  local wrapper="$NIX_OUT/bin/claude-code-acp"
  local runtime="$TARGET_DIR/$ACP_RUNTIME"
  local adapters=() adapter executable claude file leftover
  if [[ ! -e "$wrapper" ]]; then
    fail "required AI agent executable not found: $wrapper"
    return 0
  fi
  # The adapter's npm package, located as claude-code-acp-portable
  # (nix/packages.nix) does: nixpkgs renamed it once already.
  shopt -s nullglob
  adapters=("$NIX_OUT"/lib/node_modules/*/claude-*-acp)
  shopt -u nullglob
  if [[ ${#adapters[@]} -ne 1 ]]; then
    fail "expected one claude-agent-acp npm package under $NIX_OUT/lib/node_modules, found ${#adapters[@]}"
    return 0
  fi
  adapter="${adapters[0]}"
  if [[ ! -f "$adapter/package.json" || ! -f "$adapter/dist/index.js" ]]; then
    fail "$adapter has no package.json or dist/index.js"
    return 0
  fi
  executable="$(claude_code_executable "$wrapper")"
  if [[ -z "$executable" ]]; then
    fail "$wrapper sets no CLAUDE_CODE_EXECUTABLE, so which Claude Code to bundle is unknown"
    return 0
  fi
  # pkgs.claude-code is a makeBinaryWrapper around upstream's executable.
  claude="$(dirname "$executable")/.$(basename "$executable")-wrapped"
  [[ -e "$claude" ]] || claude="$executable"
  if [[ ! -f "$claude" ]]; then
    fail "the Claude Code executable $claude does not exist"
    return 0
  fi
  if is_nix_wrapper "$claude"; then
    fail "$claude is a Nix wrapper, not the Claude Code executable it wraps"
    return 0
  fi

  rm -rf "${runtime:?}" "${TARGET_DIR:?}/$ACP_LAUNCHER"
  mkdir -p "$runtime"
  # -L: the output is a symlinkJoin, so copy the files, not links into the store.
  cp -RL "$adapter" "$runtime/package"
  chmod -R u+w "$runtime/package"
  # npm's links for package scripts; nothing runs them, and they are links.
  rm -rf "${runtime:?}/package/node_modules/.bin"
  # The SDK's per-platform native Claude Code (an optional dependency). The
  # adapter uses it only when CLAUDE_CODE_EXECUTABLE is unset, which the
  # launcher never leaves it; shipping it would add a second, unpinned
  # Claude Code of about 200 MB.
  find "$runtime/package" -type d -path '*/node_modules/@anthropic-ai/claude-agent-sdk-*' -prune -exec rm -rf {} +
  while IFS= read -r file; do
    unpatch_store_shebang "$file"
  done < <(grep -rlaE "$(store_path_regex)" "$runtime/package" || true)
  cp -fL "$claude" "$runtime/claude"
  chmod u+w,+x "$runtime/claude"
  write_acp_bootstrap "$runtime/launch.mjs"
  write_acp_launcher "$TARGET_DIR/$ACP_LAUNCHER"

  # The bundled `claude` is checked like codex-acp (above), not here: its
  # remaining store references can only be load commands, which
  # fix-macos-nix-refs.sh rewrites or refuses after staging.
  leftover="$(grep -rlaE "$(store_path_regex)" "$runtime/package" "$runtime/launch.mjs" "$TARGET_DIR/$ACP_LAUNCHER" | head -5 || true)"
  if [[ -n "$leftover" ]]; then
    fail "the staged claude-code-acp still names $STORE_DIR paths, so it cannot run on a Mac without Nix:"
    sed 's/^/    /' <<<"$leftover" >&2
  fi
  echo "  Staged claude-code-acp: $adapter and $claude -> $runtime, launcher $TARGET_DIR/$ACP_LAUNCHER"
}

mkdir -p "$TARGET_DIR"

stage "$(real_executable codex)" codex
stage "$NIX_OUT/bin/codex-code-mode-host" codex-code-mode-host
stage "$(real_executable codex-acp)" codex-acp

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

stage_claude_code_acp

if [[ $FAILURES -gt 0 ]]; then
  echo "Error: $FAILURES AI agent staging check(s) failed" >&2
  exit 1
fi
