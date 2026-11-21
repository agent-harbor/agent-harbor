#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

set -euo pipefail

# Resolve Mermaid CLI (mmdc)
if command -v mmdc >/dev/null 2>&1; then
  MMDC_CMD="mmdc"
else
  # Inside a Nix dev shell we must not fallback; require fixing flake.nix
  if [[ -n "${IN_NIX_SHELL:-}" ]]; then
    echo "mmdc (mermaid-cli) not found in Nix dev shell. Fix flake.nix devShell inputs; no fallbacks allowed." >&2
    exit 127
  fi
  # Outside Nix shell: allow best-effort yarn fallback with system Chrome/Chromium
  if command -v yarn >/dev/null 2>&1; then
    MMDC_CMD="yarn dlx @mermaid-js/mermaid-cli"
    for bin in chromium chromium-browser google-chrome google-chrome-stable; do
      if command -v "$bin" >/dev/null 2>&1; then
        export PUPPETEER_EXECUTABLE_PATH="$(command -v "$bin")"
        export PUPPETEER_PRODUCT=chrome
        export PUPPETEER_SKIP_CHROMIUM_DOWNLOAD=1
        break
      fi
    done
  else
    echo "mmdc (mermaid-cli) not found. Install mermaid-cli or run inside Nix dev shell." >&2
    exit 127
  fi
fi

TMPDIR_ROOT="${TMPDIR:-/tmp}"
FAILED=0

# mmdc renders each block in headless Chromium through Puppeteer. Chromium's
# own sandbox needs unprivileged user namespaces or a setuid chrome-sandbox
# helper, and where neither is available (some Linux hosts and containers) it
# aborts at launch ("zygote_host_impl_linux.cc ... Check failed"), which this
# script used to report as a syntax error in the first block it tried. The
# input is this repository's own Markdown, rendered locally and discarded, so
# the browser sandbox protects nothing here; run Chromium without it.
# https://pptr.dev/troubleshooting#setting-up-chrome-linux-sandbox
PUPPETEER_CONFIG="$(mktemp "$TMPDIR_ROOT/mmdc-puppeteer.$$.XXXX")"
trap 'rm -f "$PUPPETEER_CONFIG"' EXIT
printf '{"args":["--no-sandbox"]}\n' >"$PUPPETEER_CONFIG"

validate_file() {
  local file="$1"
  local tmpdir
  tmpdir="$(mktemp -d "$TMPDIR_ROOT/mmdc.$$.$(basename "$file").XXXX")"
  trap "rm -rf \"$tmpdir\"" RETURN

  local in_block=0
  local block_no=0
  local line_no=0
  while IFS= read -r line; do
    line_no=$((line_no + 1))
    case "$line" in
    '```mermaid'*)
      if [[ $in_block -eq 0 ]]; then
        in_block=1
        block_no=$((block_no + 1))
        : >"$tmpdir/block_${block_no}.mmd"
        continue
      fi
      ;;
    '```'*)
      if [[ $in_block -eq 1 ]]; then
        in_block=0
        # validate the block by attempting render
        local in_file="$tmpdir/block_${block_no}.mmd"
        local out_file="$tmpdir/block_${block_no}.svg"
        local log_file="$tmpdir/block_${block_no}.log"
        if ! $MMDC_CMD -p "$PUPPETEER_CONFIG" -i "$in_file" -o "$out_file" --quiet >"$log_file" 2>&1; then
          # Show mmdc's own message: a parse error names the line, and a
          # browser that fails to launch is not mistaken for a syntax error.
          echo "Mermaid error: $file: block $block_no" >&2
          sed 's/^/  /' "$log_file" >&2
          FAILED=1
        fi
        continue
      fi
      ;;
    esac
    if [[ $in_block -eq 1 ]]; then
      printf '%s\n' "$line" >>"$tmpdir/block_${block_no}.mmd"
    fi
  done <"$file"
}

if [[ $# -eq 0 ]]; then
  # Every Markdown file under specs/, at any depth. `find` does not follow
  # symbolic links to directories, so the `specs/Public -> .` link is not
  # walked again (a `specs/**/*.md` glob either loops through it under
  # globstar or, without globstar, matches one level only and lists every
  # file twice).
  while IFS= read -r f; do
    set -- "$@" "$f"
  done < <(find specs -name '*.md' | LC_ALL=C sort)
fi

for f in "$@"; do
  # A symbolic link to a document is checked as its target; one to a
  # directory (the `specs/Public` loop, if passed explicitly) is skipped.
  [[ -f "$f" ]] || continue
  validate_file "$f"
done

exit $FAILED
