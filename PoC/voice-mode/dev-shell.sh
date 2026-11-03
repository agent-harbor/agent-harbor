# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Shared entry into a voice-mode prototype's development shell. Every
# prototype's entry script sources this file and calls
#
#   voice_poc_dev_shell <flake dir> "$0" "$@"
#
# before anything else. The second argument is the script to re-execute; a
# relative path to it (`bash run.sh` gives $0 = run.sh) is made absolute
# first, because `direnv exec` and `nix develop -c` look a slash-less name up
# on PATH and a relative one would break if the shell changed directory. Any
# other command (check_fleet.py passes `bash -c ...`) is run as given. The
# call returns when the shell of <flake dir> is already active. Otherwise it
# re-executes the script inside that shell and does not return. "Active"
# means VOICE_POC_SHELL names <flake dir>: each prototype flake's shellHook
# exports its own name (voice-mode for PoC/voice-mode/flake.nix, the
# directory name for the nested ones), and the innermost `use flake .` of a
# direnv chain sets it last.
#
# Two ways in, both of which keep the shell's store paths alive across the
# host's automatic Nix garbage collection. That matters because the uv venvs
# under ~/.cache/agent-harbor/voice-poc/ point at the shell's Python by its
# /nix/store path; a collected Python breaks every venv built on it.
#
# 1. direnv (preferred), when <flake dir>/.envrc is allowed. nix-direnv
#    keeps the shell as a GC root under <flake dir>/.direnv/, and the
#    `source_up` chain also layers the repository's own shell (the agents'
#    ACP adapters, the pinned Rust toolchain and Apple SDK).
#    https://github.com/nix-community/nix-direnv#usage
# 2. `nix develop --profile`, when direnv is missing or the .envrc is not
#    allowed. The profile under ~/.cache/agent-harbor/voice-poc/gcroots/ is
#    registered as a GC root (nix develop --help, "--profile"). This shell
#    has only the prototype's own flake, not the repository's shell, so
#    scripts that need the latter (brain: claude-code-acp; rust-call-core
#    and wake-and-voice-id: cargo) say so and ask for `direnv allow`.
#
# Never `nix shell nixpkgs#...` or a bare `nix develop`: neither leaves a GC
# root, and the former also follows the user's registry instead of the
# prototypes' flake.lock.

# The VOICE_POC_SHELL name of the flake in directory $1.
voice_poc_shell_name() {
  local dir="$1"
  if [[ -f "$dir/../dev-shell.sh" ]]; then
    basename "$dir" # a nested prototype flake: PoC/voice-mode/<name>
  else
    echo voice-mode # PoC/voice-mode itself
  fi
}

# Exit status 0 when direnv is installed and has allowed $1/.envrc.
# `direnv status --json` reports the .envrc found from the current directory
# with "allowed": 0 for Allowed (1 is NotAllowed, 2 Denied; direnv
# internal/cmd/rc.go, AllowStatus).
voice_poc_direnv_allowed() {
  # VOICE_POC_NO_DIRENV=1 forces the nix develop entry (check_fleet.py tests it).
  [[ -z "${VOICE_POC_NO_DIRENV:-}" ]] || return 1
  command -v direnv >/dev/null || return 1
  local status
  status=$(cd "$1" && direnv status --json 2>/dev/null) || return 1
  # The found .envrc must be this directory's own, not a parent's.
  [[ "$status" == *"\"path\": \"$1/.envrc\""* ]] || return 1
  [[ "$status" =~ \"foundRC\":[[:space:]]*\{[[:space:]]*\"allowed\":[[:space:]]*0, ]]
}

voice_poc_dev_shell() {
  local dir name
  dir=$(cd "$1" && pwd)
  shift
  # An existing file is the calling script: name it by its absolute path.
  if [[ -f "$1" && "$1" != /* ]]; then
    set -- "$(cd "$(dirname "$1")" && pwd)/$(basename "$1")" "${@:2}"
  fi
  name=$(voice_poc_shell_name "$dir")
  if [[ "${VOICE_POC_SHELL:-}" == "$name" ]]; then
    unset VOICE_POC_SHELL_ENTERING
    return 0
  fi
  # A shell that does not export the expected name would otherwise re-enter
  # itself forever.
  if [[ "${VOICE_POC_SHELL_ENTERING:-}" == "$dir" ]]; then
    echo "error: entered the dev shell of $dir, but it set VOICE_POC_SHELL='${VOICE_POC_SHELL:-}', not '$name'" >&2
    exit 1
  fi
  export VOICE_POC_SHELL_ENTERING="$dir"
  if voice_poc_direnv_allowed "$dir"; then
    exec direnv exec "$dir" "$@"
  fi
  local roots="${VOICE_POC_GCROOTS:-$HOME/.cache/agent-harbor/voice-poc/gcroots}"
  mkdir -p "$roots"
  echo "note: $dir/.envrc is not allowed (or direnv is missing); entering the flake alone" \
    "with nix develop, GC-rooted at $roots/$name. \`direnv allow $dir\` also layers the repository's shell." >&2
  exec nix --extra-experimental-features 'nix-command flakes' develop "$dir" \
    --profile "$roots/$name" -c "$@"
}

# Fail with a pointer to direnv when a command only the repository's shell
# provides is missing (the nix develop fallback above lacks it).
voice_poc_require_repo_shell() {
  local cmd
  for cmd in "$@"; do
    if ! command -v "$cmd" >/dev/null; then
      echo "error: $cmd is missing: it comes from the repository's dev shell, which only the direnv" \
        "entry layers in. Run \`direnv allow\` in PoC/voice-mode and the prototype's directory." >&2
      exit 1
    fi
  done
}
