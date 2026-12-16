#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Check that a macOS app bundle's claude-code-acp runs without Nix, on the
# `node` on PATH until ah-node ships (AHE-M3), with the app's RunAsNode fuse off
# (specs/Packaging.md, PKG-AREQ11 as amended 2026-12-16, and "Bundled AI agents").
#
# Usage:
#   scripts/check-macos-claude-code-acp.sh [--expect-claude-version <v>] <Agent Harbor.app>
#
# Run on the signed app, it exercises what signing can break: the bundled
# adapter tree and the bundled Claude Code with the entitlements it is signed
# with. Every command runs under `env -i` with only /usr/bin:/bin on PATH
# (AH_CLAUDE_CODE_ACP_CHECK_PATH) and, for the adapter, the directory of the
# caller's `node`, so nothing else from Nix or the runner's shell can stand in
# for a missing piece:
#
#   0. With no `node` on PATH, `claude-code-acp --version` must exit 127 and
#      name Node.js: the launcher fails with a message that names the fix and
#      never falls back to the app's executable.
#   1. `claude-code-acp --version` must print the adapter's version, read from
#      the bundled package.json. The adapter imports the Claude Agent SDK
#      before it answers, so this also loads the bundled npm tree.
#   2. `claude-code-acp --cli --help` makes the adapter run the Claude Code
#      that CLAUDE_CODE_EXECUTABLE names with `--help`, whose usage line
#      ("Usage: claude") must appear. (The adapter answers `--version`
#      itself, before it looks at `--cli`.)
#   3. The bundled `claude-code-acp-runtime/claude --version` must report
#      "<version> (Claude Code)", and <version> must be
#      --expect-claude-version when that is given.
#
# Before any of them it reads the app's Electron fuse wire, and fails at once,
# naming the fuse, unless RunAsNode is disabled: the fuse must stay off
# (specs/Sensitive-Store-Key-Custody.md, Client hardening), and a wire the
# check cannot read fails too, so the fuse can never quietly come back.
# Fuses: <https://www.electronjs.org/docs/latest/tutorial/fuses>.
#
# Each command is bounded (AH_CLAUDE_CODE_ACP_CHECK_MAX_SECS, default 300 s),
# because the first launch of a newly signed executable on macOS can take tens
# of seconds (46 s, 35 s and 36 s measured on the release runners;
# issues/2026-11-22-the-macos-release-webui-check-counts-a-slow-first-launch-and-hides-the-servers-log.org)
# and a hang must fail the check rather than the job's time limit. Each
# command's report gives its elapsed time, the signal that ended it, if any,
# and every process it ran as or started (a GUI app shows its helpers there).
#
# Used by .github/workflows/release.yml (build-macos, after "Sign App Bundle")
# and scripts/fleet_sign_macos.py (verify). tests/macos_claude_code_acp_contract.py
# runs it against a fixture app.

set -euo pipefail

usage() {
  echo "Usage: $0 [--expect-claude-version <version>] <app bundle>" >&2
  exit 2
}

EXPECT_CLAUDE_VERSION=""
while [[ $# -gt 0 ]]; do
  case "$1" in
  --expect-claude-version)
    [[ $# -ge 2 && -n "$2" ]] || usage
    EXPECT_CLAUDE_VERSION="$2"
    shift 2
    ;;
  -*) usage ;;
  *) break ;;
  esac
done
[[ $# -eq 1 ]] || usage
readonly APP="$1"
readonly MAX_SECS="${AH_CLAUDE_CODE_ACP_CHECK_MAX_SECS:-300}"
# The PATH the launcher gets: macOS's system directories, which hold the
# readlink and sed it may use and no Node.js, and, for the adapter's runs, the
# directory of the caller's node.
# Overridable only so the contract test can run it on Linux distributions
# whose /usr/bin and /bin are nearly empty (NixOS).
readonly SYSTEM_PATH="${AH_CLAUDE_CODE_ACP_CHECK_PATH:-/usr/bin:/bin}"
[[ "$MAX_SECS" =~ ^[1-9][0-9]*$ ]] || {
  echo "AH_CLAUDE_CODE_ACP_CHECK_MAX_SECS must be a positive integer, is '$MAX_SECS'" >&2
  exit 2
}

readonly CLI="$APP/Contents/Resources/cli"
readonly LAUNCHER="$CLI/claude-code-acp"
readonly PACKAGE_JSON="$CLI/claude-code-acp-runtime/package/package.json"

log() { printf '[check-claude-code-acp] %s\n' "$*"; }
die() {
  printf '[check-claude-code-acp] FAIL: %s\n' "$*" >&2
  exit 1
}

[[ -x "$LAUNCHER" ]] || die "$LAUNCHER is missing or not executable"
[[ -f "$PACKAGE_JSON" ]] || die "$PACKAGE_JSON is missing"
# The first "version" key, which npm writes at the top level before any nested one.
ADAPTER_VERSION="$(grep -o '"version"[[:space:]]*:[[:space:]]*"[^"]*"' "$PACKAGE_JSON" | head -n 1 | sed 's/.*"\([^"]*\)"$/\1/' || true)"
[[ -n "$ADAPTER_VERSION" ]] || die "no top-level \"version\" in $PACKAGE_JSON"
# The node the adapter runs on until ah-node (AHE-M3): the caller's.
NODE="$(command -v node || true)"
[[ -n "$NODE" ]] || die "node is not on PATH: until ah-node ships (AHE-M3) the bundled claude-code-acp runs on the node on PATH, so the check needs one (Node.js 22.12 or newer)"
readonly NODE
readonly ADAPTER_PATH="$SYSTEM_PATH:$(dirname "$NODE")"

# run_as_node_fuse <app>: the state of the RunAsNode fuse of the app's
# Electron, from the fuse wire @electron/fuses writes: the sentinel, the wire
# version (1), the wire length, then one byte per fuse ('0' disabled, '1'
# enabled, 'r' removed, 0x90 Electron's default); RunAsNode is fuse 0. On
# macOS the wire is in the Electron framework, where @electron/fuses flips it,
# and a universal binary has one per slice.
# <https://github.com/electron/fuses/blob/main/src/constants.ts>,
# <https://github.com/electron/fuses/blob/main/src/index.ts> (pathToFuseFile).
# Prints "disabled <file>" when every wire found (one per slice) has
# RunAsNode disabled, "not-disabled <file>" when any does not, or "absent".
# Python reads
# the bytes because macOS's grep and sed cannot match a binary reliably; both
# callers (release.yml in the dev shell, fleet_sign_macos.py) run with it.
run_as_node_fuse() {
  command -v python3 >/dev/null || die "python3 is needed to read the app's Electron fuses"
  python3 -I - "$1" <<'EOF'
import plistlib
import sys
from pathlib import Path

SENTINEL = b"dL7pKGdnNz796PbbjQWNKmHXBZaB9tsX"
DISABLED = 0x30
contents = Path(sys.argv[1]) / "Contents"
candidates = [contents / "Frameworks/Electron Framework.framework/Electron Framework"]
try:
    with (contents / "Info.plist").open("rb") as handle:
        candidates.append(contents / "MacOS" / plistlib.load(handle)["CFBundleExecutable"])
except (OSError, KeyError, TypeError, ValueError, plistlib.InvalidFileException):
    pass
for path in candidates:
    if not path.is_file():
        continue
    image = path.read_bytes()
    states = []
    position = image.find(SENTINEL)
    while position >= 0:
        wire = position + len(SENTINEL)
        if wire + 2 < len(image) and image[wire] == 1 and image[wire + 1] > 0:
            states.append(image[wire + 2])
        position = image.find(SENTINEL, position + 1)
    if states:
        print(("disabled " if all(s == DISABLED for s in states) else "not-disabled ") + str(path))
        sys.exit(0)
print("absent")
EOF
}

FUSE="$(run_as_node_fuse "$APP")" || die "could not read the Electron fuses of $APP"
case "$FUSE" in
"disabled "*) log "PASS: the RunAsNode Electron fuse is disabled (${FUSE#disabled })." ;;
"not-disabled "*)
  die "the RunAsNode Electron fuse is not disabled in ${FUSE#not-disabled }. It must stay off (specs/Sensitive-Store-Key-Custody.md, Client hardening; specs/Packaging.md PKG-AREQ11): electron-app/build-resources/fuses.config.cjs disables it and electron-builder's afterPack flips it."
  ;;
*) die "no Electron fuse wire found in $APP, so the check cannot tell that RunAsNode is off (specs/Packaging.md PKG-AREQ11); a shipped app's Electron Framework carries one" ;;
esac

WORK="$(mktemp -d "${TMPDIR:-/tmp}/check-claude-code-acp.XXXXXX")"
CHILD=""
cleanup() {
  if [[ -n "$CHILD" ]]; then
    kill "$CHILD" 2>/dev/null || true
  fi
  rm -rf "${WORK:?}"
}
trap cleanup EXIT
mkdir -p "$WORK/home"

# note_processes <pid> <file>: append "<pid> <command line>" for the process
# and every process under it to <file>. Best effort: a process can exit
# between ps and awk, and that must not fail the check.
note_processes() {
  ps -A -ww -o pid= -o ppid= -o args= 2>/dev/null | awk -v root="$1" '
    { pid[NR] = $1; parent[NR] = $2; $1 = ""; $2 = ""; sub(/^ +/, ""); command[NR] = $0 }
    END {
      seen[root] = 1
      for (i = 1; i <= NR; i++) if (pid[i] == root) print pid[i] " " command[i]
      do {
        added = 0
        for (i = 1; i <= NR; i++)
          if (seen[parent[i]] && !seen[pid[i]]) { seen[pid[i]] = 1; added = 1; print pid[i] " " command[i] }
      } while (added)
    }' >>"$2" || true
}

# report_run <name> <shown> <elapsed> <status>: how the command ended (an exit
# status, a signal, or "timeout"), and the processes it ran as or started
# while the check watched it.
report_run() {
  local name="$1" shown="$2" elapsed="$3" status="$4" signal
  if [[ "$status" == timeout ]]; then
    log "'$shown' was still running after ${elapsed}s."
  elif [[ "$status" -gt 128 ]]; then
    signal="$(kill -l "$((status - 128))" 2>/dev/null || echo "?")"
    log "'$shown' took ${elapsed}s and was killed by signal $((status - 128)) (SIG${signal#SIG}, exit status $status)."
  else
    log "'$shown' took ${elapsed}s (exit status $status)."
  fi
  if [[ -s "$WORK/$name.processes" ]]; then
    log "Processes '$shown' ran as or started:"
    sort -u -n "$WORK/$name.processes" | cut -c 1-400 | sed 's/^/    /'
  fi
}

# run_bounded <name> <path> <command...>: run the command under env -i with
# PATH=<path>, with output in $WORK/<name>.out and .err; returns its exit
# status, or fails on a timeout.
run_bounded() {
  local name="$1" run_path="$2" start status=0 shown
  shift 2
  shown="${*#"$CLI/"}"
  start=$SECONDS
  : >"$WORK/$name.processes"
  /usr/bin/env -i PATH="$run_path" HOME="$WORK/home" TMPDIR="$WORK" \
    "$@" </dev/null >"$WORK/$name.out" 2>"$WORK/$name.err" &
  CHILD=$!
  while kill -0 "$CHILD" 2>/dev/null; do
    note_processes "$CHILD" "$WORK/$name.processes"
    if [[ $((SECONDS - start)) -ge $MAX_SECS ]]; then
      kill "$CHILD" 2>/dev/null || true
      CHILD=""
      report_run "$name" "$shown" "$((SECONDS - start))" timeout
      cat "$WORK/$name.err" >&2 || true
      die "'$shown' did not finish within ${MAX_SECS}s"
    fi
    sleep 1
  done
  wait "$CHILD" || status=$?
  CHILD=""
  report_run "$name" "$shown" "$((SECONDS - start))" "$status"
  return "$status"
}

show() {
  echo "--- stdout ---" >&2
  head -c 4000 "$WORK/$1.out" >&2 || true
  echo "--- stderr ---" >&2
  head -c 4000 "$WORK/$1.err" >&2 || true
}

if PATH="$SYSTEM_PATH" command -v node >/dev/null 2>&1; then
  log "SKIP: $SYSTEM_PATH holds a node, so the launcher's no-node message cannot be checked here."
else
  status=0
  run_bounded no-node "$SYSTEM_PATH" "$LAUNCHER" --version || status=$?
  if [[ $status -ne 127 ]] || ! grep -q 'Node.js' "$WORK/no-node.err"; then
    show no-node
    die "with no node on PATH, 'claude-code-acp --version' exited $status; it must exit 127 with a message naming Node.js (specs/Packaging.md PKG-AREQ11)"
  fi
  log "PASS: with no node on PATH the launcher exits 127 and names the fix."
fi

status=0
run_bounded adapter "$ADAPTER_PATH" "$LAUNCHER" --version || status=$?
if [[ $status -ne 0 || "$(tr -d '\r' <"$WORK/adapter.out")" != "$ADAPTER_VERSION" ]]; then
  show adapter
  die "'claude-code-acp --version' exited $status and did not print the bundled adapter's version $ADAPTER_VERSION"
fi
log "PASS: the bundled adapter $ADAPTER_VERSION runs on $NODE."

status=0
run_bounded adapter-cli "$ADAPTER_PATH" "$LAUNCHER" --cli --help || status=$?
if [[ $status -ne 0 ]] || ! grep -q 'Usage: claude' "$WORK/adapter-cli.out"; then
  show adapter-cli
  die "'claude-code-acp --cli --help' exited $status without Claude Code's 'Usage: claude' line"
fi
log "PASS: the adapter runs the Claude Code that CLAUDE_CODE_EXECUTABLE names."

status=0
run_bounded claude "$SYSTEM_PATH" "$CLI/claude-code-acp-runtime/claude" --version || status=$?
CLAUDE_LINE="$(grep -m 1 '(Claude Code)' "$WORK/claude.out" || true)"
if [[ $status -ne 0 || -z "$CLAUDE_LINE" ]]; then
  show claude
  die "the bundled Claude Code's --version exited $status without a '(Claude Code)' version line"
fi
if [[ -n "$EXPECT_CLAUDE_VERSION" && "${CLAUDE_LINE%% *}" != "$EXPECT_CLAUDE_VERSION" ]]; then
  die "the bundled Claude Code reports '$CLAUDE_LINE', expected $EXPECT_CLAUDE_VERSION"
fi
log "PASS: the bundled Claude Code runs: $CLAUDE_LINE"
