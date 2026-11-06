#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Install this repository's git hooks: prek's shims, wrapped so that a hook
# run outside the dev shell enters it first.
#
# Why the wrapper exists. Every hook in `.pre-commit-config.yaml` is
# `language: system`: its `entry` (`python3 ...`, `cargo ...`, `just ...`)
# is resolved on the PATH of whoever runs git. Inside the Nix dev shell that
# PATH has every tool; outside it (a terminal without direnv, an IDE's git
# integration, a GUI client) it often has none of them, and prek reports the
# first missing interpreter as a bare
#
#   No such file or directory (os error 2)
#
# -- which is how the `migrations-release-tags` pre-push hook
# (`python3 scripts/hooks/check-migrations-append-only.py --pre-push`) failed
# every push made outside the shell. prek's shim itself does nothing about
# the environment: it only locates the prek binary.
#
# What this script does:
#
#   1. Runs `prek install` with the arguments it is given (so the hook types
#      still come from `default_install_hook_types`, or from `--hook-type`).
#   2. Rewrites every hook prek installed into a wrapper that keeps prek's
#      own lines verbatim (the `PREK=` location and the `exec "$PREK" ...
#      hook-impl` line) and, before them, re-executes itself inside the dev
#      shell through `scripts/nix-env.sh` when it is not already there.
#
# The wrapper keeps prek's header and `ID:` line, so prek still recognizes
# the file as its own shim: a later bare `prek install` replaces it with the
# plain shim (which the next dev-shell entry wraps again) instead of moving it
# aside to `<hook>.legacy` and chaining to it.
#
# When Reprobuild owns the hooks (`repro hooks ensure --vcs`; its dispatcher
# is `pre-commit` and runs prek as the preserved user hook), installing would
# shadow the dispatcher, so this script only prepares the hook environments
# -- the behaviour the dev shell had before this script existed.
#
# Keeping Reprobuild's dispatchers. All worktrees share `.git/hooks`, and in
# a Reprobuild workspace each `<hook>` there is a dispatcher ("# reprobuild
# hook dispatcher"): it runs the repo's own hook, kept as `<hook>.repro-local`,
# then Reprobuild's `<hook>.repro-managed` (for pre-push, the publication
# gate). `prek install` and python `pre-commit install` both MOVE a hook they
# do not own to `<hook>.legacy` and take the slot. `.legacy` holds one file, so
# when one manager has already displaced the dispatcher (python `pre-commit
# install`, from another shell, leaves its shim in the slot and the dispatcher
# at `.legacy`), the next `prek install` moves that shim onto `.legacy` and
# the dispatcher is gone: prek in the slot, python pre-commit's shim at
# `.legacy`, which prek runs in "migration mode" and which aborts every commit.
# The repro hooks stop running. devops-modules hit exactly this on 2026-10-29
# (pre-commit 4.5.1, prek 0.3.11) and fixed it in its git-hooks installation
# script (commit 3793f32f, lib/git-hooks-reprobuild-handoff.nix). This script
# runs its own installer rather than that module, so the same two steps are
# ported here:
#
#   * `ah_hooks_reprobuild_snapshot`, BEFORE prek runs, copies aside every
#     dispatcher it finds, in the slot or at `.legacy` behind a generated
#     pre-commit/prek shim;
#   * `ah_hooks_reprobuild_handoff`, AFTER, puts a dispatcher left at
#     `.legacy` back in its slot, restores from the copy any dispatcher the
#     installer destroyed, and chains the shim prek wrote as
#     `<hook>.repro-local`, the layout `repro hooks ensure --vcs` produces. It
#     then removes a generated shim stranded at `.legacy` behind a dispatcher
#     (chained, it re-enters migration mode) and a generated `.repro-local`
#     for a stage the config no longer installs. A hook that is not a
#     pre-commit/prek shim is never moved or removed; the handoff names it and
#     points at `repro hooks ensure --vcs`.
#
# Without a dispatcher in the repository both steps do nothing.
#
# Concurrent installs. All worktrees share `.git/hooks`, and the dev shell runs
# this script on every entry, so several worktrees entering it at once run
# several installs on one directory. prek 0.3.11 writes a hook in place
# (`install_hook_script` in crates/prek/src/cli/install.rs: open with O_TRUNC,
# then write) and moves an existing hook that does not contain its `ID:` to
# `<hook>.legacy`. So when install A has truncated the slot but not yet written
# it, install B reads an empty file, renames it to `<hook>.legacy`, and A's
# write lands in the renamed file: prek's whole plain shim at `.legacy`, behind
# the wrapper. prek then runs that file as a legacy hook, refuses it ("prek's
# Git shim is installed in migration mode") and fails every commit or push,
# which is what happened on 2026-11-06. Bare concurrent `prek install`s race
# the same way. Two measures, in `main`:
#
#   * `ah_hooks_lock` serialises installs of one repository on a lock in its
#     git common directory: flock(1) where it exists (Linux), a mkdir lock
#     elsewhere (macOS ships no flock(1); Git for Windows may not). Waiting is
#     bounded (AH_GIT_HOOKS_LOCK_TIMEOUT, default 30s): on timeout the install
#     fails with a message instead of holding a dev-shell entry open.
#   * `ah_hooks_remove_stranded_shims` removes a pre-commit/prek shim found at
#     `<hook>.legacy` behind this script's wrapper. It carries no user hook (a
#     user hook at `.legacy` is not a generated shim and is kept), and it is how
#     a checkout already in that state, or one raced by an install the lock
#     cannot see (a bare `prek install`, an older checkout's installer), is
#     repaired on the next dev-shell entry.
#
# The wrapper itself is written to a temporary file and renamed over the slot,
# so neither prek nor git ever reads a half-written wrapper.
#
# Usage: scripts/install-git-hooks.sh [prek install arguments...]
#   e.g. scripts/install-git-hooks.sh --install-hooks
#        scripts/install-git-hooks.sh -f --hook-type pre-commit --hook-type pre-push
#
# Nested checkouts. A submodule with its own `.pre-commit-config.yaml` is its
# own git repository with its own `.git/hooks`, and nothing else installs them:
# the dev shell runs this script once, from the work tree it was entered in.
# `ah_hooks_install_nested` re-runs this script in each such checkout, which is
# how `platform` -- whose config header documents a bare `prek install` from its
# own directory -- gets hooks at all. Before that, an ordinary `git commit`
# there ran neither its prek hooks nor anything else.
#
# The dev shell runs it on entry (nix/devshell.nix, `ah_install_prek_hooks`);
# `just reinstall-pre-commit-hooks` runs it with `-f`. The behaviour of the
# installed wrapper is specified by `scripts/test_install_git_hooks.py`.

set -euo pipefail

# The marker the wrappers carry. Bump the version when the wrapper body
# changes; the installer rewrites every hook regardless, so the number is for
# humans and tests reading an installed hook.
readonly AH_WRAPPER_MARKER="# Agent Harbor dev-shell hook wrapper v1 (scripts/install-git-hooks.sh)"

# This script's own absolute path, resolved before anything changes directory:
# `ah_hooks_install_nested` re-runs it from another checkout, where a relative
# `$0` such as `scripts/install-git-hooks.sh` names nothing.
AH_HOOKS_SELF="$(cd "$(dirname "$0")" && pwd)/$(basename "$0")"
readonly AH_HOOKS_SELF

die() {
  echo "install-git-hooks: $*" >&2
  exit 1
}

# Print the path of every prek shim (plain or already wrapped) in the hooks
# directory $1, one per line.
prek_hook_files() {
  local hooks_dir="$1" file
  for file in "$hooks_dir"/*; do
    [ -f "$file" ] || continue
    # `*.ah-wrap.*` is a wrap temporary (see `main`): one left by a killed run
    # looks like a shim but is not a hook, and wrapping it would breed more.
    case "$file" in *.legacy | *.sample | *.ah-wrap.*) continue ;; esac
    # The single quotes keep `$PREK` literal: it is matched, not expanded.
    # shellcheck disable=SC2016
    if grep -q '^# File generated by prek' "$file" 2>/dev/null &&
      grep -q '^[[:space:]]*exec "\$PREK" .*hook-impl' "$file" 2>/dev/null; then
      printf '%s\n' "$file"
    fi
  done
}

# Print the wrapper for the prek shim (or an earlier wrapper) in $1.
render_wrapper() {
  local shim="$1" prek_line exec_line
  # prek's two load-bearing lines, verbatim: where prek is, and how it is
  # invoked (hook type, script version and any global arguments prek chose).
  prek_line="$(grep -m1 '^[[:space:]]*PREK=' "$shim" | sed 's/^[[:space:]]*//')"
  # shellcheck disable=SC2016 # `$PREK` is matched literally.
  exec_line="$(grep -m1 '^[[:space:]]*exec "\$PREK" .*hook-impl' "$shim" | sed 's/^[[:space:]]*//')"
  [ -n "$prek_line" ] || die "no PREK= line in $shim; refusing to wrap an unknown shim"
  [ -n "$exec_line" ] || die "no prek hook-impl line in $shim; refusing to wrap an unknown shim"

  cat <<'EOF'
#!/bin/sh
# File generated by prek: https://github.com/j178/prek
# ID: 182c10f181da4464a3eec51b83331688
EOF
  printf '%s\n' "$AH_WRAPPER_MARKER"
  cat <<'EOF'
#
# prek's shim, preceded by an entry into the Agent Harbor dev shell: every
# hook is `language: system`, so its tools exist only on the dev shell's PATH.
# Outside the shell this re-executes itself through scripts/nix-env.sh, once:
# AH_GIT_HOOK_IN_DEV_SHELL marks the re-entered run, and IN_NIX_SHELL (set by
# `nix develop` and by direnv's use_flake) marks a shell that is already the
# dev shell. Native Windows has no Nix; there prek runs directly, as before,
# on the PATH Reprobuild's environment provides.
#
# Do not edit: scripts/install-git-hooks.sh regenerates this file, and the dev
# shell runs that on every entry.

# The whole body is one compound command, so sh has parsed all of it before
# running any of it: a reinstall that replaces this file while the hook runs
# cannot change what the running hook executes.
{
HERE="$(cd "$(dirname "$0")" && pwd)"

ah_hook_in_env=
case "$(uname -s 2>/dev/null || echo unknown)" in
MINGW* | MSYS* | CYGWIN* | Windows_NT) ah_hook_in_env=1 ;;
esac
if [ -n "${IN_NIX_SHELL:-}" ] || [ -n "${AH_GIT_HOOK_IN_DEV_SHELL:-}" ]; then
  ah_hook_in_env=1
fi

if [ -z "$ah_hook_in_env" ]; then
  # Git runs hooks from the top of the work tree; ask git anyway, so a hook
  # run by hand from a subdirectory finds the same entry point.
  ah_hook_top="$(git rev-parse --show-toplevel 2>/dev/null || pwd)"
  # Walk UPWARD for the entry point instead of assuming it sits at the work
  # tree root. A hook in a nested checkout -- the `platform` submodule -- has
  # its own work tree, and the dev shell it needs is the parent checkout's,
  # which is also where its own tools come from. The dev shell does the same
  # upward walk to find its root (nix/devshell.nix). A linked worktree has its
  # own scripts/nix-env.sh at its root, so the walk stops there at once and
  # that worktree's shell is still the one entered.
  ah_hook_shell_root="$ah_hook_top"
  while [ "$ah_hook_shell_root" != / ] && [ ! -x "$ah_hook_shell_root/scripts/nix-env.sh" ]; do
    ah_hook_shell_root="$(dirname "$ah_hook_shell_root")"
  done
  ah_hook_entry="$ah_hook_shell_root/scripts/nix-env.sh"
  if [ ! -x "$ah_hook_entry" ]; then
    echo "git hook $(basename "$0"): not running in the Agent Harbor dev shell, and cannot enter it: no executable scripts/nix-env.sh at or above $ah_hook_top." >&2
    echo "Run the commit or push from inside the dev shell (\`nix develop\`, direnv), or run \`just reinstall-pre-commit-hooks\` on a checkout that has scripts/nix-env.sh." >&2
    exit 1
  fi
  # The re-entered hook deletes this file as its first act, which is how a
  # failure to enter the shell is told apart from a hook that ran and failed.
  ah_hook_started="$(mktemp "${TMPDIR:-/tmp}/ah-git-hook.XXXXXX")" || {
    echo "git hook $(basename "$0"): cannot create a temporary file to enter the Agent Harbor dev shell." >&2
    exit 1
  }
  # Remove it on every way out, an interrupted commit or push included
  # (Ctrl-C reaches the whole process group). `exit` from a signal trap runs
  # the EXIT trap, in dash and in bash alike.
  trap 'rm -f "$ah_hook_started"' EXIT
  trap 'exit 129' HUP
  trap 'exit 130' INT
  trap 'exit 143' TERM
  AH_GIT_HOOK_IN_DEV_SHELL=1
  AH_GIT_HOOK_STARTED_FILE="$ah_hook_started"
  AH_GIT_HOOK_WORKTREE="$ah_hook_top"
  export AH_GIT_HOOK_IN_DEV_SHELL AH_GIT_HOOK_STARTED_FILE AH_GIT_HOOK_WORKTREE
  # nix-env.sh runs `bash -euo pipefail "$@"` inside the dev shell; stdin (the
  # pre-push ref list) is inherited. The single quotes are deliberate: the
  # inner bash expands $0, $@ and AH_GIT_HOOK_WORKTREE.
  #
  # TWO working directories, and they are not the same one when the hook is in
  # a nested checkout. nix-env.sh runs `nix develop .`, so IT must run from the
  # checkout that owns the flake -- the shell root. The hook must run from its
  # OWN work tree, because that is what selects the hook configuration prek
  # reads. So the outer subshell enters the shell root and the inner command
  # returns to the hook's work tree.
  # shellcheck disable=SC2016
  (cd "$ah_hook_shell_root" && "$ah_hook_entry" -c 'cd "$AH_GIT_HOOK_WORKTREE" && exec "$0" "$@"' "$HERE/$(basename "$0")" "$@")
  ah_hook_status=$?
  if [ -e "$ah_hook_started" ]; then
    rm -f "$ah_hook_started"
    echo "git hook $(basename "$0"): could not enter the Agent Harbor dev shell (scripts/nix-env.sh exited with status $ah_hook_status before the hook started)." >&2
    echo "The hooks need the dev shell's tools. Check that \`nix develop\` works in $ah_hook_top, or commit/push from inside the dev shell." >&2
    [ "$ah_hook_status" -ne 0 ] || ah_hook_status=1
  fi
  exit "$ah_hook_status"
fi

if [ -n "${AH_GIT_HOOK_STARTED_FILE:-}" ]; then
  rm -f "$AH_GIT_HOOK_STARTED_FILE"
  unset AH_GIT_HOOK_STARTED_FILE
fi

EOF
  printf '%s\n' "$prek_line"
  cat <<'EOF'

# Check if the full path to prek is executable, otherwise fallback to PATH
if [ ! -x "$PREK" ]; then
    PREK="prek"
    if ! command -v prek >/dev/null 2>&1; then
        echo "git hook $(basename "$0"): prek is not on PATH in this environment; enter the Agent Harbor dev shell or run \`just reinstall-pre-commit-hooks\`." >&2
        exit 1
    fi
fi

EOF
  printf '%s\n' "$exec_line"
  printf '}\n'
}

# --- Reprobuild dispatcher snapshot and handoff -------------------------------
#
# Ported from devops-modules lib/git-hooks-reprobuild-handoff.nix (3793f32f);
# see "Keeping Reprobuild's dispatchers" in the header. Two deliberate
# differences, both because this installer is not upstream git-hooks.nix's:
#
#   * a stale generated `<hook>.repro-local` is pruned only when prek installed
#     the config's own hook types (`default_install_hook_types`). After an
#     explicit `--hook-type pre-commit` (`just reinstall-pre-commit-hooks -f
#     --hook-type ...`), a pre-push shim it did not reinstall is still current;
#   * the core.hooksPath rewrite is kept for a value another installer left,
#     although prek itself never sets one here.
#
# Nothing here fails the install: a dev shell that will not open because a hook
# file could not be moved is worse than the drift, which `repro health` reports.

ah_hooks_snapshot_dir=""

ah_hooks_is_dispatcher() { grep -q 'reprobuild hook dispatcher' "$1" 2>/dev/null; }
ah_hooks_is_generated() { grep -Eq '^# File generated by (pre-commit|prek):' "$1" 2>/dev/null; }

# Whether a hook-manager shim is chained behind a Reprobuild dispatcher in this
# repository, i.e. whether this repository's own hook configuration actually
# runs at all.
#
# The dispatcher runs the repo's own hook as `<hook>.repro-local` and then
# Reprobuild's `<hook>.repro-managed`. `repro hooks ensure --vcs` creates the
# `.repro-local` half by PRESERVING a hook it finds in the slot, so a repository
# where it ran BEFORE any hook manager did ends up with a dispatcher and nothing
# chained -- the slot is occupied, the hook exits 0, and not one configured hook
# runs. `platform` was exactly that: measured 2026-11-06, its `.git/hooks` held
# the dispatcher and the managed body with no `pre-commit.repro-local` and no
# `.legacy`, so neither its milestone lint nor its clippy, rustfmt or
# addlicense hooks had ever run on a commit.
#
# This is why the dispatcher branch of `main` cannot simply mean "leave it
# alone": leaving it alone is what kept that state. Any chained shim answers
# yes, not the one for a particular stage, because a stage the config does not
# install never gets one and would otherwise keep the installer reinstalling on
# every dev-shell entry.
ah_hooks_manager_is_chained() {
  local hooks file
  hooks="$(ah_hooks_common_dir)" || return 1
  for file in "$hooks"/*.repro-local; do
    [ -f "$file" ] && ah_hooks_is_generated "$file" && return 0
  done
  return 1
}

# The common hooks directory every worktree of this repository shares.
ah_hooks_common_dir() {
  local common
  common="$(git rev-parse --path-format=absolute --git-common-dir 2>/dev/null)" || return 1
  [ -n "$common" ] && [ -d "$common/hooks" ] || return 1
  printf '%s\n' "$common/hooks"
}

# Before the installer: copy every Reprobuild dispatcher aside.
ah_hooks_reprobuild_snapshot() {
  local hooks slot name
  ah_hooks_snapshot_dir=""
  hooks="$(ah_hooks_common_dir)" || return 0
  for slot in "$hooks"/*; do
    [ -f "$slot" ] || continue
    name="$(basename "$slot")"
    case "$name" in *.*) continue ;; esac
    if ah_hooks_is_dispatcher "$slot"; then
      :
    elif ah_hooks_is_generated "$slot" && ah_hooks_is_dispatcher "$slot.legacy"; then
      slot="$slot.legacy"
    else
      continue
    fi
    if [ -z "$ah_hooks_snapshot_dir" ]; then
      ah_hooks_snapshot_dir="$(mktemp -d "${TMPDIR:-/tmp}/ah-hooks-snapshot.XXXXXX" 2>/dev/null)" || return 0
    fi
    cp -p "$slot" "$ah_hooks_snapshot_dir/$name" 2>/dev/null || true
  done
  return 0
}

# After the installer. $1 is non-empty when prek installed the config's own
# hook types, which is what makes pruning stale chained shims safe.
ah_hooks_reprobuild_handoff() {
  local may_prune="${1:-}" hooks hp top resolved legacy slot local_hook name rechained stale saved
  rechained=" "
  hooks="$(ah_hooks_common_dir)" || {
    [ -z "$ah_hooks_snapshot_dir" ] || rm -rf -- "${ah_hooks_snapshot_dir:?}"
    ah_hooks_snapshot_dir=""
    return 0
  }

  # A relative core.hooksPath naming the common hooks directory resolves to
  # nothing in a linked worktree (where `.git` is a file): make it absolute.
  hp="$(git config --local --get core.hooksPath 2>/dev/null || true)"
  if [ -n "$hp" ] && [ "${hp#/}" = "$hp" ]; then
    top="$(git rev-parse --show-toplevel 2>/dev/null || true)"
    resolved="$(cd "$top" 2>/dev/null && cd "$hp" 2>/dev/null && pwd -P || true)"
    if [ "$hp" = ".git/hooks" ] || [ "$resolved" = "$(cd "$hooks" && pwd -P)" ]; then
      git config --local core.hooksPath "$hooks" || true
    fi
  fi

  # Dispatchers the installer moved to `.legacy`: put them back.
  for legacy in "$hooks"/*.legacy; do
    [ -f "$legacy" ] || continue
    ah_hooks_is_dispatcher "$legacy" || continue
    slot="${legacy%.legacy}"
    name="$(basename "$slot")"
    local_hook="$slot.repro-local"
    if [ -f "$slot" ] && ah_hooks_is_dispatcher "$slot"; then
      rm -f "$legacy"
      continue
    fi
    if [ -f "$slot" ]; then
      if ! ah_hooks_is_generated "$slot"; then
        echo 1>&2 "install-git-hooks: $name is not a pre-commit/prek shim; leaving the Reprobuild dispatcher at $name.legacy."
        echo 1>&2 "                   Run 'repro hooks ensure --vcs' to reconcile."
        continue
      fi
      if [ -f "$local_hook" ] && ! ah_hooks_is_generated "$local_hook"; then
        echo 1>&2 "install-git-hooks: $name.repro-local holds your own hook; not replacing it with the generated shim."
        echo 1>&2 "                   Run 'repro hooks ensure --vcs' to reconcile."
        continue
      fi
      mv -f "$slot" "$local_hook" || continue
      chmod +x "$local_hook" 2>/dev/null || true
    fi
    mv -f "$legacy" "$slot" || continue
    rechained="$rechained$name "
    echo 1>&2 "install-git-hooks: kept the Reprobuild dispatcher at .git/hooks/$name (hook manager chained as $name.repro-local)"
  done

  # Dispatchers the installer destroyed: restore them from the snapshot.
  if [ -n "$ah_hooks_snapshot_dir" ] && [ -d "$ah_hooks_snapshot_dir" ]; then
    for saved in "$ah_hooks_snapshot_dir"/*; do
      [ -f "$saved" ] || continue
      name="$(basename "$saved")"
      slot="$hooks/$name"
      local_hook="$slot.repro-local"
      ah_hooks_is_dispatcher "$slot" && continue
      ah_hooks_is_dispatcher "$slot.legacy" && continue
      if [ -f "$slot" ]; then
        if ! ah_hooks_is_generated "$slot"; then
          echo 1>&2 "install-git-hooks: $name was replaced by a hook that is not a pre-commit/prek shim; the Reprobuild dispatcher is gone."
          echo 1>&2 "                   Run 'repro hooks ensure --vcs' to reconcile."
          continue
        fi
        if [ -f "$local_hook" ] && ! ah_hooks_is_generated "$local_hook"; then
          echo 1>&2 "install-git-hooks: $name.repro-local holds your own hook; not replacing it with the generated shim."
          echo 1>&2 "                   Run 'repro hooks ensure --vcs' to reconcile."
          continue
        fi
        mv -f "$slot" "$local_hook" || continue
        chmod +x "$local_hook" 2>/dev/null || true
      fi
      cp -p "$saved" "$slot" || continue
      chmod +x "$slot" 2>/dev/null || true
      rechained="$rechained$name "
      echo 1>&2 "install-git-hooks: restored the Reprobuild dispatcher at .git/hooks/$name, which the hook installer had overwritten (hook manager chained as $name.repro-local)"
    done
    rm -rf -- "${ah_hooks_snapshot_dir:?}"
  fi
  ah_hooks_snapshot_dir=""

  # A generated shim stranded at `.legacy` behind a dispatcher.
  for legacy in "$hooks"/*.legacy; do
    [ -f "$legacy" ] || continue
    slot="${legacy%.legacy}"
    ah_hooks_is_dispatcher "$slot" || continue
    ah_hooks_is_generated "$legacy" || continue
    rm -f "$legacy" || continue
    echo 1>&2 "install-git-hooks: removed .git/hooks/$(basename "$legacy") (a hook manager shim displaced behind the Reprobuild dispatcher)"
  done

  # Stale chained shims: only after prek installed the config's hook types.
  if [ -n "$may_prune" ] && [ "$rechained" != " " ]; then
    for stale in "$hooks"/*.repro-local; do
      [ -f "$stale" ] || continue
      name="$(basename "${stale%.repro-local}")"
      case "$rechained" in *" $name "*) continue ;; esac
      ah_hooks_is_generated "$stale" || continue
      ah_hooks_is_dispatcher "$hooks/$name" || continue
      rm -f "$stale" || continue
      echo 1>&2 "install-git-hooks: removed .git/hooks/$name.repro-local (a hook manager shim for a stage the current config no longer installs)"
    done
  fi
  return 0
}

# --- Stranded shims and concurrent installs ---------------------------------
#
# See "Concurrent installs" in the header.

# The wrapper's marker line without its version: a wrapper of any version is
# ours. Anchored, so a hook of the user's that merely quotes the marker (to look
# for the wrapper, say) is not taken for the wrapper.
ah_hooks_is_wrapper() { grep -q '^# Agent Harbor dev-shell hook wrapper v[0-9]' "$1" 2>/dev/null; }

# Remove every pre-commit/prek shim at `<hook>.legacy` in the hooks directory
# $1 whose slot holds this script's wrapper. prek runs `<hook>.legacy` after its
# own hooks ("migration mode") and fails when that file is itself a prek shim;
# a python pre-commit shim there would run the same configuration a second
# time. Either way the file carries no hook of the user's: a hand-written hook
# prek moved aside is not a generated shim and is left where it is, as is
# anything behind a slot that is not the wrapper (a Reprobuild dispatcher's
# `.legacy` is the handoff's business).
ah_hooks_remove_stranded_shims() {
  local hooks_dir="$1" legacy slot
  for legacy in "$hooks_dir"/*.legacy; do
    [ -f "$legacy" ] || continue
    slot="${legacy%.legacy}"
    [ -f "$slot" ] && ah_hooks_is_wrapper "$slot" || continue
    ah_hooks_is_generated "$legacy" || continue
    ah_hooks_is_dispatcher "$legacy" && continue
    rm -f "$legacy" || continue
    echo 1>&2 "install-git-hooks: removed .git/hooks/$(basename "$legacy") (a hook manager shim stranded behind the dev-shell wrapper; prek would run it in migration mode and fail the hook)"
  done
  return 0
}

# The mkdir lock this process holds, removed on exit; empty when none is held.
ah_hooks_lock_dir=""

ah_hooks_unlock() {
  [ -n "$ah_hooks_lock_dir" ] || return 0
  rm -rf -- "${ah_hooks_lock_dir:?}"
  ah_hooks_lock_dir=""
}

# Take the install lock of this repository, waiting at most
# AH_GIT_HOOKS_LOCK_TIMEOUT seconds (default 30). It lives in the git common
# directory, which every worktree shares and which prek never treats as a hook.
#
# flock(1) is preferred: the kernel releases it when the holder dies, however it
# dies. The descriptor (9) stays open until this script exits; `main` closes it
# for the commands it runs, so a long-lived descendant cannot keep it held.
#
# Without flock(1) (macOS, Git for Windows without it), or with
# AH_GIT_HOOKS_LOCK_TOOL=mkdir (the tests use that to cover this branch on
# Linux), the lock is a directory: mkdir(2) is atomic on every platform this
# runs on, MSYS included. The holder records its pid in it and removes it on
# exit; a directory whose recorded process is gone (the holder was SIGKILLed)
# is stale and is taken over. So is one that names no process a few seconds
# after a waiter first saw it: mkdir and the pid write are two steps, a holder
# killed between them names no one, and without this every later install
# would wait out the timeout and fail. A process is gone only when neither
# `kill -0` nor ps(1) sees it: `kill -0` also fails (EPERM) for a live process
# of another user, in a repository shared between accounts. A pid reused by an
# unrelated process keeps the lock held; the timeout message names the
# directory to remove. Two waiters taking over the same stale lock at the same
# instant can both proceed; the stranded-shim cleanup repairs what that race
# could leave, so this is not made heavier to close it.
#
# A lock that cannot be created at all (a read-only git directory) is not an
# error: there is then nothing to serialise against that this script could fix.
# Whether process $1 exists (see `ah_hooks_lock` for why ps(1) too).
ah_hooks_process_exists() {
  kill -0 "$1" 2>/dev/null || ps -p "$1" >/dev/null 2>&1
}

# How long a lock directory may name no holder before it counts as abandoned.
readonly AH_HOOKS_LOCK_UNOWNED_GRACE=3

ah_hooks_lock() {
  local common timeout lock_dir holder deadline unowned_since=
  common="$(git rev-parse --path-format=absolute --git-common-dir 2>/dev/null)" || return 0
  [ -d "$common" ] || return 0
  timeout="${AH_GIT_HOOKS_LOCK_TIMEOUT:-30}"
  case "$timeout" in '' | *[!0-9]*) die "AH_GIT_HOOKS_LOCK_TIMEOUT must be a whole number of seconds, not '$timeout'" ;; esac

  if [ "${AH_GIT_HOOKS_LOCK_TOOL:-}" != mkdir ] && command -v flock >/dev/null 2>&1; then
    # The braces scope `2>/dev/null` to the open: on `exec` itself it would
    # silence this script's stderr for the rest of the run.
    { exec 9>>"$common/ah-install-git-hooks.lock"; } 2>/dev/null || return 0
    flock -w "$timeout" 9 ||
      die "another hook install of this repository still holds $common/ah-install-git-hooks.lock after ${timeout}s; the hooks were left as they are. Retry once it finishes (scripts/install-git-hooks.sh, or re-enter the dev shell)."
    return 0
  fi

  lock_dir="$common/ah-install-git-hooks.lock.d"
  [ -w "$common" ] || return 0
  # Before the mkdir, so that an install interrupted right after it still
  # removes the directory (the EXIT trap does nothing until it is ours).
  trap ah_hooks_unlock EXIT
  # The signal traps make an interrupted install release the lock too.
  trap 'exit 129' HUP
  trap 'exit 130' INT
  trap 'exit 143' TERM
  deadline=$((SECONDS + timeout))
  while ! mkdir "$lock_dir" 2>/dev/null; do
    # A failed mkdir with no directory there means the holder released it in
    # between: try again rather than proceed unlocked.
    holder=
    [ ! -d "$lock_dir" ] || holder="$(cat "$lock_dir/pid" 2>/dev/null || true)"
    if [ -n "$holder" ]; then
      unowned_since=
      if ! ah_hooks_process_exists "$holder"; then
        echo 1>&2 "install-git-hooks: taking over a stale install lock left by process $holder ($lock_dir)"
        rm -rf -- "${lock_dir:?}"
        continue
      fi
    elif [ -d "$lock_dir" ]; then
      if [ -z "$unowned_since" ]; then
        unowned_since=$SECONDS
      elif [ $((SECONDS - unowned_since)) -ge "$AH_HOOKS_LOCK_UNOWNED_GRACE" ]; then
        echo 1>&2 "install-git-hooks: taking over a stale install lock that names no process ($lock_dir)"
        rm -rf -- "${lock_dir:?}"
        unowned_since=
        continue
      fi
    fi
    if [ "$SECONDS" -ge "$deadline" ]; then
      die "another hook install of this repository (process ${holder:-unknown}) still holds $lock_dir after ${timeout}s; the hooks were left as they are. Retry once it finishes, or remove that directory if no install is running."
    fi
    sleep 0.1 2>/dev/null || sleep 1
  done
  ah_hooks_lock_dir="$lock_dir"
  printf '%s\n' "$$" >"$lock_dir/pid" || true
  return 0
}

# --- Nested checkouts -------------------------------------------------------
#
# Install the hooks of every declared submodule that carries its own hook
# configuration, by re-running this script with that checkout as the working
# directory. `prek` resolves the configuration from the working directory, so
# that re-run IS the install for that repository, hooks directory included.
#
# `platform` is the one such checkout today: a separate git repository with its
# own `.pre-commit-config.yaml` (whose header explains why -- prek in the parent
# operates on the PARENT's index, where a submodule is one gitlink, so no parent
# hook ever sees this repository's files) and its own `.git/hooks`. Nothing
# installed them: the dev shell runs this script once, from the work tree it was
# entered in, and `nix/devshell.nix`'s fallback branch only ran
# `prek prepare-hooks` there because it found a dispatcher in the slot.
#
# Driven by the declared submodule list, not by a search for nested `.git`
# entries: the set is then the repository's own, and a vendored or stray
# checkout under the tree is not silently given hooks.
#
# AH_GIT_HOOKS_NESTED stops the recursion, so a cycle between two checkouts
# cannot loop -- and that guard is also what makes this depth one: a nested
# invocation returns here immediately, so a submodule's OWN submodules are not
# reached automatically. Reaching them means running this script by hand from
# inside that submodule, which clears the guard for its subtree. Depth one is
# the deliberate choice: this workspace declares one submodule carrying its own
# configuration (`platform`), and a hook install that walked an unbounded
# submodule graph on every dev-shell entry would cost more than the drift it
# prevents. Nothing here fails the install: a dev shell that will not open
# because a submodule's hooks could not be written is worse than the drift,
# which `repro health` reports.
ah_hooks_install_nested() {
  local top path
  [ -z "${AH_GIT_HOOKS_NESTED:-}" ] || return 0
  top="$(git rev-parse --show-toplevel 2>/dev/null)" || return 0
  [ -f "$top/.gitmodules" ] || return 0
  # `git config --get-regexp` exits 1 when nothing matches, which `pipefail`
  # turns into a failing pipeline and `set -e` turns into a failed install --
  # so a `.gitmodules` that declares no `path`, or an empty one left behind by
  # removing the last submodule, aborted the whole script before `return 0`.
  # Measured 2026-11-06: exit 1 with such a file, exit 0 without one. Declaring
  # no submodules is not an error, so the no-match status is discarded here.
  git config --file "$top/.gitmodules" --get-regexp '^submodule\..*\.path$' 2>/dev/null |
    while read -r _key path; do
      [ -n "$path" ] || continue
      # Not checked out, or no configuration of its own: nothing to install.
      [ -e "$top/$path/.git" ] || continue
      [ -f "$top/$path/.pre-commit-config.yaml" ] || continue
      echo 1>&2 "install-git-hooks: installing the hooks of the nested checkout $path"
      (cd "$top/$path" && AH_GIT_HOOKS_NESTED=1 "$AH_HOOKS_SELF" "$@") || echo 1>&2 \
        "install-git-hooks: installing $path's hooks failed; run 'scripts/install-git-hooks.sh' from $path to see why."
    done || true
  return 0
}

main() {
  command -v prek >/dev/null 2>&1 || die "prek is not on PATH; run this from the dev shell"
  command -v git >/dev/null 2>&1 || die "git is not on PATH"

  local pre_commit_hook hooks_dir arg config_types=1 install_status=0
  pre_commit_hook="$(git rev-parse --git-path hooks/pre-commit)" || die "not inside a git repository"
  for arg in "$@"; do
    case "$arg" in -t | -t* | --hook-type | --hook-type=*) config_types= ;; esac
  done
  hooks_dir="$(dirname "$pre_commit_hook")"

  # Everything from here to the end reads and writes the shared hooks
  # directory, so it runs under the install lock (see "Concurrent installs").
  ah_hooks_lock

  ah_hooks_reprobuild_snapshot
  # A dispatcher in the slot means Reprobuild owns the hooks, and installing
  # over it would shadow it -- but only once prek is actually chained behind it.
  # With nothing chained, the dispatcher runs no configured hook at all
  # (`ah_hooks_manager_is_chained` says why), so the install must proceed: it
  # displaces the dispatcher to `.legacy`, and the handoff below puts it back
  # with the wrapped shim chained as `<hook>.repro-local` -- the layout
  # `repro hooks ensure --vcs` produces. Neither installer clobbers the other.
  if ah_hooks_is_dispatcher "$pre_commit_hook" && ah_hooks_manager_is_chained; then
    prek prepare-hooks 9>&- || install_status=$?
    ah_hooks_remove_stranded_shims "$hooks_dir"
    ah_hooks_reprobuild_handoff
    ah_hooks_install_nested "$@" 9>&-
    return "$install_status"
  fi

  # The handoff runs even when the install fails: a half-finished install may
  # already have moved a dispatcher, and the snapshot is the only copy left.
  prek install "$@" 9>&- || install_status=$?
  if [ "$install_status" -ne 0 ]; then
    ah_hooks_reprobuild_handoff
    die "prek install failed (status $install_status)"
  fi

  local file tmp
  while IFS= read -r file; do
    [ -n "$file" ] || continue
    tmp="$(mktemp "$file.ah-wrap.XXXXXX")"
    if ! render_wrapper "$file" >"$tmp"; then
      rm -f "$tmp"
      die "could not wrap $file"
    fi
    chmod 755 "$tmp"
    if cmp -s "$tmp" "$file"; then
      rm -f "$tmp"
    else
      # rename(2), not a rewrite in place: a hook that is running right now
      # (this script runs on dev-shell entry, which a hook itself can cause)
      # keeps reading the file it opened.
      mv -f "$tmp" "$file"
    fi
  done < <(prek_hook_files "$hooks_dir")

  # After wrapping, so that every slot prek wrote is recognisably the wrapper,
  # and over every slot rather than the hook types just installed: a stranded
  # shim behind a pre-push wrapper blocks pushes whichever types this run names.
  ah_hooks_remove_stranded_shims "$hooks_dir"

  # After wrapping, so the shim chained as `<hook>.repro-local` is the wrapper.
  ah_hooks_reprobuild_handoff "$config_types"
  ah_hooks_install_nested "$@" 9>&-
}

main "$@"
