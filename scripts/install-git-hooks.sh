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
#      still come from `default_install_hook_types`, or from `--hook-type`),
#      into a scratch directory (see "Writing the hooks atomically").
#   2. Rewrites every hook prek installed into a wrapper that keeps prek's
#      own lines verbatim (the `PREK=` location and the `exec "$PREK" ...
#      hook-impl` line) and, before them, re-executes itself inside the dev
#      shell through `scripts/nix-env.sh` when it is not already there.
#   3. Renames each finished wrapper into the hooks directory.
#
# The wrapper keeps prek's header and `ID:` line, so prek still recognizes
# the file as its own shim: a later bare `prek install` replaces it with the
# plain shim (which the next dev-shell entry wraps again) instead of moving it
# aside to `<hook>.legacy` and chaining to it.
#
# When Reprobuild owns the hooks (`repro hooks ensure --vcs`; its dispatcher
# is `pre-commit` and runs prek as the preserved user hook), installing would
# shadow the dispatcher, so this script only prepares the hook environments
# -- the behaviour the dev shell had before this script existed. That holds
# only while prek is chained behind the dispatcher for EVERY hook type the
# configuration installs (`default_install_hook_types`); one missing stage
# makes it install, and the handoff below chains each stage.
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
#     `.legacy` (or `.legacy.<n>`, see below) back in its slot, restores from
#     the copy any dispatcher that was destroyed (a racing install outside this
#     script's lock), and chains the shim prek wrote as `<hook>.repro-local`,
#     the layout `repro hooks ensure --vcs` produces. A copy whose dispatcher
#     cannot be put back (a hook of the user's holds the slot or
#     `.repro-local`) is never deleted: it is kept as
#     `<hook>.repro-dispatcher.saved`, and the handoff says where and to run
#     `repro hooks ensure --vcs`. It
#     then removes a generated shim stranded at `.legacy` behind a dispatcher
#     (chained, it re-enters migration mode) and a generated `.repro-local`
#     for a stage the config no longer installs. "Generated" is the strict
#     match (`ah_hooks_is_generated_shim`): the wrapper as this script renders
#     it, byte for byte, or prek's or python pre-commit's template line for line. A hook that is not one -- a
#     hand-written hook that merely kept a manager's header line included --
#     is never overwritten or removed; the handoff says in one line that it
#     kept it and points at `repro hooks ensure --vcs`.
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
# the same way (reported upstream: docs/upstream/prek-install-non-atomic-hook-write.md).
# Four measures, in `main`:
#
#   * Writing the hooks atomically. `ah_hooks_install_atomically` runs
#     `prek install --git-dir <scratch>`, which writes the shims to
#     `<scratch>/hooks` (prek's own option; `git -c core.hooksPath=<scratch>`
#     would not do, since prek refuses a core.hooksPath set outside the
#     repository's own config). A shim does not depend on the directory it was
#     written to: `PREK=` is prek's executable, the ID is fixed, and the hook
#     directory is found from `$0` at run time. Each shim is wrapped there and
#     renamed into the real slot, so git, prek and any other install see the
#     old hook or the new one and never an empty or half-written file. What
#     prek does to a hook already in the slot (move one that is not prek's to
#     `.legacy`; with `-f`, replace it and remove `.legacy`) is done by the
#     rename step (`ah_hooks_place_hook`) instead, so the Reprobuild handoff
#     below sees the layout it always did -- except where prek would delete or
#     overwrite something (see "What the installer deletes"). The scratch
#     directory is a dot-directory inside the hooks directory, the one place a
#     rename into the slot is sure to be atomic.
#   * `ah_hooks_lock` serialises installs of one repository on locks in its
#     git common directory: flock(1) where it exists (the dev shell ships it on
#     every platform) AND the mkdir lock older installers take, flock first;
#     the mkdir lock alone where flock is missing (a shell without it; Git for
#     Windows may not have it). Holding both while the fleet moves to flock
#     keeps out an older installer of either kind, and the fixed order rules out
#     a deadlock with one. Waiting is bounded (AH_GIT_HOOKS_LOCK_TIMEOUT,
#     default 30s, for both locks together): on timeout the install fails with
#     a message naming the holder (pid, command line, since when) instead of
#     holding a dev-shell entry open.
#   * `ah_hooks_remove_stranded_shims` removes a pre-commit/prek shim found at
#     `<hook>.legacy` behind this script's wrapper. It carries no user hook (a
#     user hook at `.legacy` is not a generated shim and is kept), and it is how
#     a checkout already in that state, or one raced by an install outside this
#     script (two bare `prek install`s, an older checkout's installer), is
#     repaired on the next dev-shell entry. A bare `prek install` racing THIS
#     script cannot strand anything: the slot it truncated is empty, and an
#     empty slot is replaced rather than moved to `.legacy`.
#
#   * `ah_hooks_remove_stale_wrap_temps` removes a `<hook>.ah-wrap.*`
#     temporary a killed install left in the hooks directory, once it is over an
#     hour old and its writer is gone (the pid its name records is not running,
#     or names a process that started after the temporary was written; or, for
#     an older installer's temporary that records none, this install holds the
#     lock). A start time is read in UTC, so a start in the hour that repeats
#     when daylight saving time ends is not misread; one that cannot be read
#     counts as the writer's. Nothing else in the directory is removed.
#
# The wrapper is always renamed over the slot, so neither prek nor git ever
# reads a half-written wrapper. python pre-commit's generated shim found in a
# slot is replaced by it rather than moved to `<hook>.legacy`, where it would
# overwrite what is there; only the exact template counts as that shim, and a
# hand-written hook is moved aside as prek moves it (`ah_hooks_place_hook`).
#
# What the installer deletes (manager, 2026-11-06). Nothing that it has not
# matched line by line against a template it knows: prek 0.3.11's shim
# (`ah_hooks_is_prek_shim`), python pre-commit's (`ah_hooks_is_python_pre_commit_shim`),
# its own wrapper (`ah_hooks_is_wrapper`: byte for byte what it renders, in the
# current template or an earlier one; the marker line alone is not enough), its
# own `*.ah-wrap.*` temporaries and `.ah-install.<pid>.XXXXXX` scratch
# directories, and its own lock and snapshot. The one other removal is a
# dispatcher at `.legacy` whose bytes are already kept in a
# `<hook>.repro-dispatcher.saved`. Anything else is kept where it is, or moved
# aside to a name that overwrites nothing (`ah_hooks_unused_name`), with a
# one-line message:
#
#   * a hook of the user's in the slot goes to `<hook>.legacy`, as prek moves
#     it, unless `.legacy` holds a hook of the user's already; then to
#     `<hook>.legacy.<n>`, which prek does not run. So does one carrying prek's
#     ID that is not prek's unchanged shim (prek would overwrite it), a copy of
#     the wrapper edited by hand among them, which at `.legacy` would fail
#     every commit in migration mode. An edited wrapper in a slot this run does
#     not install is kept where it is, not re-rendered;
#   * with `-f`, where prek deletes `.legacy` and overwrites the slot, a
#     `.legacy` that is not a generated shim and a hook of the user's in the slot
#     both go to `<hook>.legacy.<n>`; a dispatcher at `.legacy` stays there for
#     the handoff;
#   * a dispatcher that cannot be restored is kept as
#     `<hook>.repro-dispatcher.saved`, and a second dispatcher at `.legacy`
#     beside the one in the slot, a byte-for-byte copy of it included, is moved
#     there too (reusing a saved copy that holds the same bytes).
#
# A symlink is never taken for a generated shim, whatever it points to.
#
# A core.hooksPath set outside the repository (global, system or `git -c`)
# makes git run that directory's hooks instead of this repository's. The
# installer then installs nothing, as prek refuses to, touches nothing in that
# directory, and prints a loud warning naming the setting. It offers first a
# core.hooksPath of this repository's own (no sudo needed, other repositories
# keep theirs), then the commands that remove the setting. A developer's dev
# shell still opens (exit 0); in CI, told by GITHUB_ACTIONS since the dev shell
# exports CI=1 everywhere, the install fails. This holds on the branch that only
# prepares the hook environments behind a Reprobuild dispatcher as well.
#
# The dev shell passes the installer's failure on in CI too (GITHUB_ACTIONS
# set): its entry fails. For a developer a failed install is reported and the
# shell still opens (nix/devshell.nix, `ah_install_prek_hooks`).
#
# Usage: scripts/install-git-hooks.sh [prek install arguments...]
#   e.g. scripts/install-git-hooks.sh --install-hooks
#        scripts/install-git-hooks.sh -f --hook-type pre-commit --hook-type pre-push
# The arguments are read as prek reads them (`ah_hooks_read_install_args`):
# `-ft pre-commit` is `-f -t pre-commit`, and in `-tf` the f is `-t`'s value.
#
# Nested checkouts. A submodule with its own `.pre-commit-config.yaml` is its
# own git repository with its own `.git/hooks`, and nothing else installs them:
# the dev shell runs this script once, from the work tree it was entered in.
# `ah_hooks_install_nested` re-runs this script in each such checkout, which is
# how `platform` -- whose config header documents a bare `prek install` from its
# own directory -- gets hooks at all. Before that, an ordinary `git commit`
# there ran neither its prek hooks nor anything else.
#
# It does not set `submodule.recurse` or `push.recurseSubmodules`.
# `submodule.recurse=true` keeps the `platform` checkout at its pin after a
# rebase or pull, but it also makes `git reset --hard` discard uncommitted
# edits inside `platform`, so it is an opt-in
# (docs/contributors/how-to-fix-pre-commit-issues.md); the
# `submodule-checkout-current` pre-push hook warns about a stale checkout.
# The installer of ac352e2c0e did set both, so a checkout that still has
# exactly that pair, without the documented opt-in's marker
# `ah.submoduleRecurseOptIn=true`, gets a one-line notice naming the removal
# command (`ah_hooks_notice_old_submodule_recurse`); the setting itself is
# left alone.
#
# The dev shell runs it on entry (nix/devshell.nix, `ah_install_prek_hooks`);
# `just reinstall-pre-commit-hooks` runs it with `-f`. The behaviour of the
# installed wrapper is specified by `scripts/test_install_git_hooks.py`.

set -euo pipefail

# The marker the wrappers carry. The number is for humans and tests reading an
# installed hook: what tells a wrapper of this script's from a hand-edited copy
# is the whole rendering (`ah_hooks_is_wrapper`), and a change to the body keeps
# the old one in `ah_hooks_wrapper_entry` whether or not the number is bumped.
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
# directory $1, one per line; with $2 non-empty, only those the strict match
# recognises (see below).
prek_hook_files() {
  local hooks_dir="$1" strict="${2:-}" file name
  for file in "$hooks_dir"/*; do
    [ -f "$file" ] || continue
    # `*.ah-wrap.*` is a wrap temporary (see `main`): one left by a killed run
    # looks like a shim but is not a hook, and wrapping it would breed more.
    # `.legacy.<n>` and `.repro-dispatcher.saved` are files moved or copied aside
    # (`ah_hooks_unused_name`): kept as they are, not hooks.
    case "$file" in *.legacy | *.legacy.* | *.repro-dispatcher.saved* | *.sample | *.ah-wrap.*) continue ;; esac
    # The single quotes keep `$PREK` literal: it is matched, not expanded.
    # shellcheck disable=SC2016
    grep -q '^# File generated by prek' "$file" 2>/dev/null &&
      grep -q '^[[:space:]]*exec "\$PREK" .*hook-impl' "$file" 2>/dev/null || continue
    # In the hooks directory, re-rendering (which keeps only the PREK= and exec
    # lines) overwrites the file, so it takes the strict match: prek's
    # unchanged shim or the wrapper. A hook of the user's that kept prek's
    # header and exec line is left as it is. What prek just wrote into the
    # scratch directory is prek's own whatever its template.
    # A symlink is the user's (`ah_hooks_is_generated_shim`): re-rendered, the
    # link would be replaced by a file.
    if [ -n "$strict" ] && { [ -L "$file" ] || { ! ah_hooks_is_wrapper "$file" && ! ah_hooks_is_prek_shim "$file"; }; }; then
      # A copy of the wrapper edited by hand: kept as it is, and said to be.
      # (In a slot this run installs, `ah_hooks_place_hook` has moved it aside.)
      if ah_hooks_has_wrapper_marker "$file"; then
        name="${file##*/}"
        echo 1>&2 "install-git-hooks: kept .git/hooks/$name as it is (it carries the dev-shell wrapper's marker but is not a wrapper this installer renders, so it may be your own hook); move it aside and run 'scripts/install-git-hooks.sh --hook-type ${name%%.*}' to install the wrapper."
      fi
      continue
    fi
    printf '%s\n' "$file"
  done
}

# Print the wrapper for the prek shim (or a wrapper) in $1, in template $2:
# `current` (the default) or one of AH_HOOKS_EARLIER_WRAPPER_TEMPLATES, which
# only `ah_hooks_is_wrapper` asks for, to recognise an earlier wrapper.
render_wrapper() {
  local shim="$1" template="${2:-current}" prek_line exec_line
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
  ah_hooks_wrapper_entry "$template" || die "no wrapper template '$template'"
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

# The wrapper's marker line and dev-shell entry, up to prek's `PREK=` line, in
# template $1. Everything else the wrapper holds is the same in every template
# so far: prek's header and ID before it, prek's two lines and the PATH
# fallback between them after it. Both templates carry marker v1.
#
#   * current: since e8b388d709 (2026-11-06), which walks upward for
#     scripts/nix-env.sh so that a nested checkout enters its parent's shell;
#   * 5024f17908: the first wrapper (2026-10-27, unchanged through
#     7ae1bf8e35), which entered the shell at the work tree's own root.
#
# An earlier template is kept verbatim, never edited: `ah_hooks_is_wrapper`
# recognises a wrapper only as a byte-for-byte rendering of one of these, and
# that is what lets an unmodified old wrapper be upgraded while a hand-edited
# one is moved aside. A change to the current template adds the old one here.
readonly AH_HOOKS_EARLIER_WRAPPER_TEMPLATES="5024f17908"

ah_hooks_wrapper_entry() {
  case "$1" in
  current)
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
    ;;
  5024f17908)
    printf '%s\n' '# Agent Harbor dev-shell hook wrapper v1 (scripts/install-git-hooks.sh)'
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
  ah_hook_entry="$ah_hook_top/scripts/nix-env.sh"
  if [ ! -x "$ah_hook_entry" ]; then
    echo "git hook $(basename "$0"): not running in the Agent Harbor dev shell, and cannot enter it: $ah_hook_entry is missing or not executable." >&2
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
  export AH_GIT_HOOK_IN_DEV_SHELL AH_GIT_HOOK_STARTED_FILE
  # nix-env.sh runs `bash -euo pipefail "$@"` inside the dev shell; stdin (the
  # pre-push ref list) is inherited. The single quotes are deliberate: the
  # inner bash expands $0 and $@.
  # shellcheck disable=SC2016
  (cd "$ah_hook_top" && "$ah_hook_entry" -c 'exec "$0" "$@"' "$HERE/$(basename "$0")" "$@")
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
    ;;
  *) return 1 ;;
  esac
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

# Whether $1 names anything at all, a dangling symlink included.
ah_hooks_exists() { [ -e "$1" ] || [ -L "$1" ]; }

# A name for a file moved or copied aside that overwrites nothing: $1 when it is
# free, else the first free one of `$1.1`, `$1.2`, ...; with $2 = numbered, always
# one of those. `<hook>.legacy.<n>` and `<hook>.repro-dispatcher.saved` are
# names neither git, prek nor Reprobuild's dispatcher runs, and that
# `prek_hook_files` and the snapshot never take for a hook.
ah_hooks_unused_name() {
  local base="$1" n=1
  if [ "${2:-}" != numbered ] && ! ah_hooks_exists "$base"; then
    printf '%s\n' "$base"
    return 0
  fi
  while ah_hooks_exists "$base.$n"; do n=$((n + 1)); done
  printf '%s\n' "$base.$n"
}

# The slot a hook moved aside belongs to: `<hook>` for `<hook>.legacy` and for
# `<hook>.legacy.<n>`. Fails for any other name.
ah_hooks_aside_slot() {
  local n
  case "$1" in
  *.legacy) printf '%s\n' "${1%.legacy}" ;;
  *.legacy.*)
    n="${1##*.legacy.}"
    case "$n" in '' | *[!0-9]*) return 1 ;; esac
    printf '%s\n' "${1%.legacy.*}"
    ;;
  *) return 1 ;;
  esac
}

# Whether a Reprobuild dispatcher sits beside slot $1, moved aside: at
# `<hook>.legacy` or `<hook>.legacy.<n>`.
ah_hooks_dispatcher_aside() {
  local file
  for file in "$1.legacy" "$1".legacy.*; do
    [ -f "$file" ] || continue
    ah_hooks_aside_slot "$file" >/dev/null || continue
    ! ah_hooks_is_dispatcher "$file" || return 0
  done
  return 1
}

# Print the name of a `<hook>.repro-dispatcher.saved` or `.saved.<n>` in the
# hooks directory $3 for hook $2 that holds exactly the bytes of file $1; fail
# when there is none.
ah_hooks_saved_copy_of() {
  local file="$1" base="$3/$2.repro-dispatcher.saved" target
  for target in "$base" "$base".*; do
    [ -f "$target" ] && [ ! -L "$target" ] || continue
    case "${target#"$base"}" in '' | .[0-9] | .[0-9]*[0-9]) ;; *) continue ;; esac
    cmp -s "$file" "$target" || continue
    basename "$target"
    return 0
  done
  return 1
}

# Keep snapshot copy $1 of the dispatcher of hook $2 in the hooks directory $3,
# as `<hook>.repro-dispatcher.saved` (`.saved.<n>` when that name holds something
# else), and print the name it is kept under. A copy already there byte for byte
# is reused, so a repeated install does not pile up copies.
ah_hooks_save_dispatcher() {
  local saved="$1" target
  if target="$(ah_hooks_saved_copy_of "$saved" "$2" "$3")"; then
    printf '%s\n' "$target"
    return 0
  fi
  target="$(ah_hooks_unused_name "$3/$2.repro-dispatcher.saved")"
  cp -p "$saved" "$target" 2>/dev/null || return 1
  basename "$target"
}

# Whether file $1 carries a hook manager's header line. LOOSE: a hook of the
# user's edited from a generated shim carries it too. So it only ever decides
# what to look at (`ah_hooks_reprobuild_snapshot`, `ah_hooks_manager_is_chained`)
# or what to say; whether a file may be deleted or overwritten is decided by the
# strict `ah_hooks_is_generated_shim`.
ah_hooks_has_generated_header() { grep -Eq '^# File generated by (pre-commit|prek):' "$1" 2>/dev/null; }

# Why file $1, which `ah_hooks_is_generated_shim` does not recognise, is kept:
# the words of a one-line "kept" message.
ah_hooks_not_generated_reason() {
  if ah_hooks_has_generated_header "$1"; then
    printf "it carries a hook manager's header but is not an unchanged pre-commit/prek shim, so it may be your own hook"
  else
    printf 'not a pre-commit/prek shim'
  fi
}

# Print, one per line, the hook types this repository's prek configuration
# installs: its top-level `default_install_hook_types`, or `pre-commit` when it
# sets none (prek's default, as pre-commit's:
# https://pre-commit.com/#top_level-default_install_hook_types). With no
# configuration at all, too: prek then installs nothing, and the answer only
# decides whether to call it. Fails when the setting is there but is not a
# list of hook-type names this can read; the caller then installs, which is
# always safe, rather than trusting a guess.
#
# The value is read without a YAML parser, since this runs on every dev-shell
# entry before the dev shell has one: a flow list on the key's line
# (`[pre-commit, pre-push]`, quoted or not) or a block list of `- name` lines
# under it. Those are the two spellings pre-commit's documentation uses.
ah_hooks_declared_stages() {
  local top config="" candidate stages stage
  top="$(git rev-parse --show-toplevel 2>/dev/null)" || return 1
  # prek's own lookup order for the default configuration file.
  for candidate in "$top/.pre-commit-config.yaml" "$top/.pre-commit-config.yml"; do
    if [ -f "$candidate" ]; then
      config="$candidate"
      break
    fi
  done
  if [ -z "$config" ]; then
    printf 'pre-commit\n'
    return 0
  fi
  stages="$(awk '
    function strip(s) {
      gsub(/^[ \t"'\'']+|[ \t"'\'']+$/, "", s)
      return s
    }
    in_block {
      if ($0 ~ /^[ \t]*(#.*)?$/) next
      if ($0 ~ /^[ \t]*-/) {
        item = $0
        sub(/^[ \t]*-/, "", item)
        sub(/[ \t]+#.*$/, "", item)
        print strip(item)
        next
      }
      exit
    }
    /^default_install_hook_types[ \t]*:/ {
      found = 1
      value = $0
      sub(/^[^:]*:/, "", value)
      sub(/[ \t]+#.*$/, "", value)
      value = strip(value)
      if (value == "") { in_block = 1; next }
      if (value ~ /^\[.*\]$/) {
        n = split(substr(value, 2, length(value) - 2), items, ",")
        for (i = 1; i <= n; i++) if (strip(items[i]) != "") print strip(items[i])
        exit
      }
      print "?"
      exit
    }
    END { if (!found) print "pre-commit" }
  ' "$config" 2>/dev/null)" || return 1
  [ -n "$stages" ] || return 1
  # Every entry must look like a git hook name, so that a value this did not
  # understand (an anchor, a flow list spread over lines) is a failure, not a
  # stage called `[pre-commit,`.
  while IFS= read -r stage; do
    case "$stage" in '' | *[!a-z-]*) return 1 ;; esac
  done <<<"$stages"
  printf '%s\n' "$stages"
}

# Whether hook type $2 is installed in the hooks directory $1 in a way that
# runs this repository's configured hooks for it.
#
#   * A Reprobuild dispatcher in the slot runs `<hook>.repro-local` and then
#     its own managed hook, and runs nothing of ours unless a hook-manager shim
#     is there and executable (the dispatcher skips one without the bit). A
#     hook of the user's there runs none of the configured hooks either, so it
#     does not count, as it never did: the install then reports it as kept and
#     names `repro hooks ensure --vcs`.
#   * Anything else in the slot is what a plain install deals with. Only a
#     hook-manager shim there (the wrapper carries prek's header) counts.
ah_hooks_stage_is_installed() {
  local slot="$1/$2"
  ! ah_hooks_is_dispatcher "$slot" || slot="$slot.repro-local"
  [ -f "$slot" ] && [ -x "$slot" ] && ah_hooks_has_generated_header "$slot"
}

# Whether this repository's own hook configuration runs, through a Reprobuild
# dispatcher, for EVERY hook type the configuration installs
# (`ah_hooks_declared_stages`).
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
# alone": leaving it alone is what kept that state. Nor can it mean "some
# stage is chained": that was this function until 2026-11-24, and it left
# `pre-push` unchained wherever `pre-commit` was. Measured that day on the CI
# bare hosts, most agent-harbor checkouts held `pre-commit.repro-local` and no
# `pre-push.repro-local`, so the dispatcher ran Reprobuild's gate and skipped
# remote-tip-current, landing-queue-check, submodule-checkout-current and the
# whole-workspace clippy gate without a word, and direct pushes to `agents`
# went through ungated (issues/2026-11-04-ah-hook-installer-leaves-a-missing-
# local-chain-behind-repro-dispatchers.org). So each stage the configuration
# installs is asked about separately. A stage it does not install never gets
# a shim and is not asked about, or the installer would reinstall on every
# dev-shell entry.
ah_hooks_manager_is_chained() {
  local hooks stages stage
  hooks="$(ah_hooks_common_dir)" || return 1
  stages="$(ah_hooks_declared_stages)" || return 1
  while IFS= read -r stage; do
    ah_hooks_stage_is_installed "$hooks" "$stage" || return 1
  done <<<"$stages"
  return 0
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
    elif ah_hooks_has_generated_header "$slot" && ah_hooks_is_dispatcher "$slot.legacy"; then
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
  local aside copy kept why keep_snapshot="" put_back_first=() put_back_rest=()
  rechained=" "
  hooks="$(ah_hooks_common_dir)" || {
    # The hooks directory went away during the run. A snapshot holds the only
    # copy of a dispatcher, so only an empty one is removed.
    if [ -n "$ah_hooks_snapshot_dir" ] && ! rmdir -- "$ah_hooks_snapshot_dir" 2>/dev/null; then
      echo 1>&2 "install-git-hooks: the hooks directory is gone; the Reprobuild dispatchers it held are kept in $ah_hooks_snapshot_dir"
    fi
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

  # Dispatchers the installer moved aside, to `.legacy` or, when that held a
  # hook of the user's, to `.legacy.<n>` (`ah_hooks_place_hook`): put them back.
  # The one the snapshot copied out of the slot goes first, so that when two
  # dispatchers are aside for one slot, the one that was in it returns to it.
  for legacy in "$hooks"/*.legacy "$hooks"/*.legacy.*; do
    [ -f "$legacy" ] || continue
    slot="$(ah_hooks_aside_slot "$legacy")" || continue
    ah_hooks_is_dispatcher "$legacy" || continue
    if [ -n "$ah_hooks_snapshot_dir" ] && cmp -s "$legacy" "$ah_hooks_snapshot_dir/$(basename "$slot")"; then
      put_back_first+=("$legacy")
    else
      put_back_rest+=("$legacy")
    fi
  done
  # `${a[@]+...}`: an empty array is unset to `set -u` in bash before 4.4 (macOS).
  for legacy in ${put_back_first[@]+"${put_back_first[@]}"} ${put_back_rest[@]+"${put_back_rest[@]}"}; do
    [ -f "$legacy" ] || continue
    slot="$(ah_hooks_aside_slot "$legacy")" || continue
    name="$(basename "$slot")"
    aside="$(basename "$legacy")"
    local_hook="$slot.repro-local"
    if [ -f "$slot" ] && ah_hooks_is_dispatcher "$slot"; then
      # A dispatcher is in the slot already. The one aside cannot stay where it
      # is: prek, chained as `.repro-local`, would run it as its legacy hook,
      # and it would run the chain again. It is kept, even a byte-for-byte copy
      # of the slot's (it is not a template this script knows), as
      # `<hook>.repro-dispatcher.saved`, a name nothing runs. Only when a saved
      # copy holding exactly these bytes is there already does it go: its bytes
      # are then kept twice over, and a repeated install piles up no copies.
      if copy="$(ah_hooks_saved_copy_of "$legacy" "$name" "$hooks")"; then
        rm -f -- "$legacy" &&
          echo 1>&2 "install-git-hooks: removed .git/hooks/$aside, a Reprobuild dispatcher already saved byte for byte as .git/hooks/$copy."
      else
        copy="$(ah_hooks_unused_name "$slot.repro-dispatcher.saved")"
        if cmp -s "$legacy" "$slot"; then
          why="a copy of the Reprobuild dispatcher in .git/hooks/$name; delete it if you do not need it."
        else
          why="a Reprobuild dispatcher that differs from the one in .git/hooks/$name; compare the two and delete the copy you do not need."
        fi
        ah_hooks_move_aside "$legacy" "$copy" "moved .git/hooks/$aside to $(basename "$copy"): $why" || true
      fi
      continue
    fi
    # `ah_hooks_exists`, not `-f`: a symlink in the slot, dangling or not, is
    # the user's and is not renamed over.
    if ah_hooks_exists "$slot"; then
      if ! ah_hooks_is_generated_shim "$slot"; then
        echo 1>&2 "install-git-hooks: kept .git/hooks/$name ($(ah_hooks_not_generated_reason "$slot")) and left the Reprobuild dispatcher at $aside; run 'repro hooks ensure --vcs' to reconcile."
        continue
      fi
      if ah_hooks_exists "$local_hook" && ! ah_hooks_is_generated_shim "$local_hook"; then
        echo 1>&2 "install-git-hooks: kept .git/hooks/$name.repro-local ($(ah_hooks_not_generated_reason "$local_hook")) and left the Reprobuild dispatcher at $aside; run 'repro hooks ensure --vcs' to reconcile."
        continue
      fi
      mv -f "$slot" "$local_hook" || continue
      chmod +x "$local_hook" 2>/dev/null || true
    fi
    mv -f "$legacy" "$slot" || continue
    rechained="$rechained$name "
    echo 1>&2 "install-git-hooks: kept the Reprobuild dispatcher at .git/hooks/$name (hook manager chained as $name.repro-local)"
  done

  # Dispatchers the installer destroyed: restore them from the snapshot. A
  # snapshot copy is the only one left, so it is deleted only when its
  # dispatcher is back in the slot or still beside it (kept aside above, which
  # said so). One that cannot be restored is kept as
  # `<hook>.repro-dispatcher.saved` (`ah_hooks_save_dispatcher`), and if even
  # that fails, the snapshot directory is kept.
  if [ -n "$ah_hooks_snapshot_dir" ] && [ -d "$ah_hooks_snapshot_dir" ]; then
    for saved in "$ah_hooks_snapshot_dir"/*; do
      [ -f "$saved" ] || continue
      name="$(basename "$saved")"
      slot="$hooks/$name"
      local_hook="$slot.repro-local"
      ah_hooks_is_dispatcher "$slot" && continue
      ah_hooks_dispatcher_aside "$slot" && continue
      kept=""
      # `ah_hooks_exists`, not `-f`: `cp` onto a symlink, dangling or not,
      # writes through it, and `mv` onto one replaces the user's link.
      if ah_hooks_exists "$slot" && ! ah_hooks_is_generated_shim "$slot"; then
        kept="kept .git/hooks/$name ($(ah_hooks_not_generated_reason "$slot")), which replaced the Reprobuild dispatcher"
      elif [ -f "$slot" ] && ah_hooks_exists "$local_hook" && ! ah_hooks_is_generated_shim "$local_hook"; then
        kept="kept .git/hooks/$name.repro-local ($(ah_hooks_not_generated_reason "$local_hook")), so the Reprobuild dispatcher the install overwrote is not restored"
      elif [ -f "$slot" ] && ! mv -f "$slot" "$local_hook"; then
        kept="could not chain .git/hooks/$name as $name.repro-local, so the Reprobuild dispatcher the install overwrote is not restored"
      else
        # The generated shim that was in the slot, if any, is `.repro-local` now.
        if [ -f "$local_hook" ] && ah_hooks_is_generated_shim "$local_hook"; then
          chmod +x "$local_hook" 2>/dev/null || true
        fi
        cp -p "$saved" "$slot" || kept="could not restore the Reprobuild dispatcher at .git/hooks/$name"
      fi
      if [ -n "$kept" ]; then
        if copy="$(ah_hooks_save_dispatcher "$saved" "$name" "$hooks")"; then
          echo 1>&2 "install-git-hooks: $kept; it is saved as .git/hooks/$copy: run 'repro hooks ensure --vcs' to recreate the dispatcher (or move the copy back to .git/hooks/$name), then delete the copy."
        else
          keep_snapshot=1
          echo 1>&2 "install-git-hooks: $kept; its only copy is kept at $saved: run 'repro hooks ensure --vcs' to recreate the dispatcher."
        fi
        continue
      fi
      chmod +x "$slot" 2>/dev/null || true
      rechained="$rechained$name "
      echo 1>&2 "install-git-hooks: restored the Reprobuild dispatcher at .git/hooks/$name, which the hook installer had overwritten (hook manager chained as $name.repro-local)"
    done
    [ -n "$keep_snapshot" ] || rm -rf -- "${ah_hooks_snapshot_dir:?}"
  fi
  ah_hooks_snapshot_dir=""

  # A generated shim stranded at `.legacy` behind a dispatcher. Recognised as
  # strictly as behind the wrapper (`ah_hooks_is_generated_shim`): a hook of the
  # user's that prek moved aside carries no hook manager's template, even when
  # it carries pre-commit's header line.
  for legacy in "$hooks"/*.legacy; do
    [ -f "$legacy" ] || continue
    slot="${legacy%.legacy}"
    ah_hooks_is_dispatcher "$slot" || continue
    ah_hooks_is_generated_shim "$legacy" || continue
    rm -f "$legacy" || continue
    echo 1>&2 "install-git-hooks: removed .git/hooks/$(basename "$legacy") (a hook manager shim displaced behind the Reprobuild dispatcher)"
  done

  # Stale chained shims: only after prek installed the config's hook types, and
  # only a generated shim by the strict match. A `.repro-local` that merely
  # carries a hook manager's header is kept, and said to be; one without the
  # header is a hook of the user's for that stage, as `repro hooks ensure --vcs`
  # chains it, and nothing is said.
  if [ -n "$may_prune" ] && [ "$rechained" != " " ]; then
    for stale in "$hooks"/*.repro-local; do
      [ -f "$stale" ] || continue
      name="$(basename "${stale%.repro-local}")"
      case "$rechained" in *" $name "*) continue ;; esac
      ah_hooks_is_dispatcher "$hooks/$name" || continue
      if ! ah_hooks_is_generated_shim "$stale"; then
        ! ah_hooks_has_generated_header "$stale" ||
          echo 1>&2 "install-git-hooks: kept .git/hooks/$name.repro-local ($(ah_hooks_not_generated_reason "$stale")), although the current config no longer installs $name."
        continue
      fi
      rm -f "$stale" || continue
      echo 1>&2 "install-git-hooks: removed .git/hooks/$name.repro-local (a hook manager shim for a stage the current config no longer installs)"
    done
  fi
  return 0
}

# --- Stranded shims and concurrent installs ---------------------------------
#
# See "Concurrent installs" in the header.

# Whether file $1 carries the wrapper's marker line, of any version. LOOSE, like
# `ah_hooks_has_generated_header`: a copy of the wrapper edited by hand carries
# it too, so it decides only what to look at and what to say. Anchored, so a
# hook of the user's that merely quotes the marker is not taken for one.
ah_hooks_has_wrapper_marker() { grep -q '^# Agent Harbor dev-shell hook wrapper v[0-9]' "$1" 2>/dev/null; }

# Whether file $1 is a wrapper this installer renders, unchanged: a regular file
# (not a symlink) byte for byte equal to what `render_wrapper` makes of it, in
# the current template or an earlier one (`ah_hooks_wrapper_entry`). Rendering
# keeps only the file's own `PREK=` and `exec "$PREK" ... hook-impl` lines, so
# those two are also held to the shape `ah_hooks_is_prek_shim` accepts: an edit
# to either (a command appended to it) does not render itself back into a
# wrapper. Anything else that carries the marker is the user's hook: it is not
# overwritten, and a slot holding one is moved aside (`ah_hooks_place_hook`).
ah_hooks_is_wrapper() {
  local file="$1" template
  [ -f "$file" ] && [ ! -L "$file" ] || return 1
  ah_hooks_has_wrapper_marker "$file" || return 1
  # shellcheck disable=SC2016 # The template's `$` is matched literally.
  awk '
    !p && /^[[:space:]]*PREK=/ { p = 1; if ($0 !~ /^PREK="([^"\\$`]|\\.)*"$/) bad = 1 }
    !e && /^[[:space:]]*exec "\$PREK" .*hook-impl/ { e = 1; if ($0 !~ /^exec "\$PREK" hook-impl [^;&|`]* -- "\$@"$/) bad = 1 }
    END { exit !(p && e && !bad) }
  ' "$file" 2>/dev/null || return 1
  for template in current $AH_HOOKS_EARLIER_WRAPPER_TEMPLATES; do
    # A subshell: `render_wrapper` dies on a file it cannot render.
    (render_wrapper "$file" "$template") 2>/dev/null | cmp -s - "$file" && return 0
  done
  return 1
}

# Remove every pre-commit/prek shim at `<hook>.legacy` in the hooks directory
# $1 whose slot holds this script's wrapper. prek runs `<hook>.legacy` after its
# own hooks ("migration mode") and fails when that file is itself a prek shim;
# a python pre-commit shim there would run the same configuration a second
# time. Either way the file carries no hook of the user's: a hand-written hook
# prek moved aside is not a generated shim and is left where it is, as is
# anything behind a slot that is not the wrapper (a Reprobuild dispatcher's
# `.legacy` is the handoff's business).
#
# A shim of either manager is recognised only by its whole template
# (`ah_hooks_is_prek_shim`, `ah_hooks_is_python_pre_commit_shim`), since a hook
# of the user's that carries a manager's header line is not one. This
# script's own wrapper (`ah_hooks_is_wrapper`) counts as prek's shim.
#
# `ah_hooks_is_generated_shim` is that strict match, and it is the only test
# that lets this script delete or overwrite a hook: here, and everywhere in the
# Reprobuild handoff (the cleanup of `.legacy` behind a dispatcher, replacing a
# `.repro-local` with the shim being chained, and pruning a stale
# `.repro-local`), and in `ah_hooks_place_hook`. The loose
# `ah_hooks_has_generated_header` never does. A symlink is never a generated
# shim, whatever it points to: no hook manager writes one, so it is the user's.
ah_hooks_is_generated_shim() {
  [ ! -L "$1" ] || return 1
  ah_hooks_is_wrapper "$1" || ah_hooks_is_prek_shim "$1" || ah_hooks_is_python_pre_commit_shim "$1"
}

# Whether file $1 is a shim prek generated, unchanged: prek's header and ID
# line, an `exec "$PREK" hook-impl ... -- "$@"` line, and no line that prek's
# template (`install_hook_script`, crates/prek/src/cli/install.rs; 0.3.11)
# does not write: the shebang, `HERE=`, a `PREK="<path>"` line, the PATH
# fallback block and blank lines. Anything else -- a check of the user's added,
# the header alone -- makes it the user's hook.
ah_hooks_is_prek_shim() {
  [ -f "$1" ] || return 1
  grep -q '^# File generated by prek:' "$1" 2>/dev/null || return 1
  # The single quotes keep the template's `$` and `"` literal.
  # shellcheck disable=SC2016
  awk -v id="$AH_PREK_SHIM_ID" '
    { sub(/\r$/, "") }
    NR == 1 { if ($0 !~ /^#!/) bad = 1; next }
    $0 ~ /^# File generated by prek: [^ ]+$/ { header = 1; next }
    $0 == "# ID: " id { has_id = 1; next }
    $0 == "" { next }
    $0 == "HERE=\"$(cd \"$(dirname \"$0\")\" && pwd)\"" { next }
    $0 ~ /^PREK="([^"\\$`]|\\.)*"$/ { next }
    $0 == "# Check if the full path to prek is executable, otherwise fallback to PATH" { next }
    $0 == "if [ ! -x \"$PREK\" ]; then" { next }
    $0 == "    PREK=\"prek\"" { next }
    $0 == "fi" { next }
    $0 ~ /^exec "\$PREK" hook-impl [^;&|`]* -- "\$@"$/ { execs++; next }
    { bad = 1 }
    END { exit !(header && has_id && execs == 1 && !bad) }
  ' "$1" 2>/dev/null
}

ah_hooks_remove_stranded_shims() {
  local hooks_dir="$1" legacy slot
  for legacy in "$hooks_dir"/*.legacy; do
    [ -f "$legacy" ] || continue
    slot="${legacy%.legacy}"
    # Any copy of the wrapper, edited ones included: what is removed is the
    # generated shim at `.legacy`, never the slot, and an edited wrapper still
    # runs prek, which fails on that shim in migration mode.
    [ -f "$slot" ] && ah_hooks_has_wrapper_marker "$slot" || continue
    ah_hooks_is_generated_shim "$legacy" || continue
    ah_hooks_is_dispatcher "$legacy" && continue
    rm -f "$legacy" || continue
    echo 1>&2 "install-git-hooks: removed .git/hooks/$(basename "$legacy") (a hook manager shim stranded behind the dev-shell wrapper; prek would run it in migration mode and fail the hook)"
  done
  return 0
}

# Whether file $1 is a shim python pre-commit generated, unchanged: its hook
# template (pre_commit/resources/hook-tmpl) with only the parts
# `_install_hook_script` (pre_commit/commands/install_uninstall.py, 4.x)
# fills in left to vary. Compared line for line:
#
#   * the shebang line, whatever it names (a `#!/bin/sh` line before it is
#     what pre-commit writes on Windows);
#   * the line ending: on Windows the shim is written in text mode, so every
#     line ends in CRLF; a trailing CR is dropped before comparing;
#   * the header and the ID line with pre-commit's CURRENT_HASH
#     (138fd403...). The PRIOR_HASHES belong to older templates of another
#     shape, which this does not recognise;
#   * the templated block: an `INSTALL_PYTHON=<word>` line and an
#     `ARGS=(hook-impl <word>...)` line between `# start templated` and
#     `# end templated`, each word as shlex.quote writes one (bare safe
#     characters, or single-quoted, a `'` in it as `'"'"'`), so a line that
#     runs anything else is not the template's;
#   * the fixed tail: upstream's (exec the recorded python, else `pre-commit`
#     on PATH), or nixpkgs' patched one (exec its own store path).
#
# Anything else -- a line added or edited, the header alone, the structure
# without the header -- is not the generated shim, and is treated as the
# user's hook. The shim itself carries nothing of the user's: pre-commit
# regenerates it from the configuration on every install.
ah_hooks_is_python_pre_commit_shim() {
  [ -f "$1" ] || return 1
  grep -q '^# File generated by pre-commit: https://pre-commit.com' "$1" 2>/dev/null || return 1
  # The single quotes keep the template's `$` and `"` literal.
  # shellcheck disable=SC2016
  awk '
    { sub(/\r$/, ""); line[NR] = $0 }
    END {
      # One word as shlex.quote writes it; q is a single quote.
      q = sprintf("%c", 39)
      word = "([A-Za-z0-9@%+=:,./_-]|" q "[^" q "]*" q "|\"" q "\")+"
      first = 1
      if (NR >= 2 && line[1] == "#!/bin/sh" && line[2] ~ /^#!/) first = 2
      n = 0
      for (i = first; i <= NR; i++) {
        l = line[i]
        if (i == first) {
          if (l !~ /^#!/) exit 1
          l = "#!"
        } else if (l ~ ("^INSTALL_PYTHON=" word "$")) {
          l = "INSTALL_PYTHON="
        } else if (l ~ ("^ARGS=[(]hook-impl( " word ")*[)]$")) {
          l = "ARGS=(hook-impl)"
        } else if (l ~ /^exec \/[A-Za-z0-9._+\/-]*\/pre-commit "\$\{ARGS\[@\]\}"$/) {
          l = "exec PRE-COMMIT"
        }
        got[++n] = l
      }
      want = "#!\n# File generated by pre-commit: https://pre-commit.com\n# ID: 138fd403232d2ddd5efb44317e38bf03\n\n# start templated\nINSTALL_PYTHON=\nARGS=(hook-impl)\n# end templated\n\nHERE=\"$(cd \"$(dirname \"$0\")\" && pwd)\"\nARGS+=(--hook-dir \"$HERE\" -- \"$@\")\n\n"
      upstream = want "if [ -x \"$INSTALL_PYTHON\" ]; then\n    exec \"$INSTALL_PYTHON\" -mpre_commit \"${ARGS[@]}\"\nelif command -v pre-commit > /dev/null; then\n    exec pre-commit \"${ARGS[@]}\"\nelse\n    echo '"'"'`pre-commit` not found.  Did you forget to activate your virtualenv?'"'"' 1>&2\n    exit 1\nfi\n"
      nixpkgs = want "exec PRE-COMMIT\n"
      text = ""
      for (i = 1; i <= n; i++) text = text got[i] "\n"
      exit !(text == upstream || text == nixpkgs)
    }
  ' "$1" 2>/dev/null
}

# The mkdir lock this process holds, removed on exit; empty when none is held.
ah_hooks_lock_dir=""

# Non-empty while this process holds the flock lock on descriptor 9.
ah_hooks_lock_flocked=""
# Non-empty once this process holds either lock (see `ah_hooks_remove_stale_wrap_temps`).
ah_hooks_lock_held=""

# Release both locks, in the reverse of the order they were taken.
ah_hooks_unlock() {
  if [ -n "$ah_hooks_lock_dir" ]; then
    rm -rf -- "${ah_hooks_lock_dir:?}"
    ah_hooks_lock_dir=""
  fi
  if [ -n "$ah_hooks_lock_flocked" ]; then
    # Closing the descriptor releases flock(2); exit would too, but a
    # short-lived child that inherited it must not outlast the release.
    { exec 9>&-; } 2>/dev/null || true
    ah_hooks_lock_flocked=""
  fi
  ah_hooks_lock_held=""
}

# Everything this run leaves only while it runs: the mkdir lock and prek's
# scratch hooks directory (see `ah_hooks_install_atomically`). The EXIT trap
# runs it, and the signal traps exit so that it runs on an interrupt too
# (`exit` from a signal trap runs the EXIT trap, in dash and in bash alike).
ah_hooks_cleanup() {
  ah_hooks_unlock
  ah_hooks_remove_scratch
}

# Whether process $1 exists (see `ah_hooks_lock` for why ps(1) too).
#
# `ps -o pid= -p`, not a bare `ps -p`: on macOS the default output format
# includes `time`, which now needs an entitlement the shell does not have, so
# `ps -p <pid>` prints the row and still exits 1 -- for any pid, including the
# caller's own. Reading EPERM from `kill -0` plus that exit as "the holder is
# gone" is how this function came to declare pid 1 dead and take over a lock
# held by another account's live installer, which is the one thing
# `ah_hooks_lock` calls ps(1) to prevent. Naming a field keeps ps off the
# entitled columns; the rest of this file already asks that way
# (`-o args=`, `-o lstart=`).
ah_hooks_process_exists() {
  kill -0 "$1" 2>/dev/null || ps -o pid= -p "$1" >/dev/null 2>&1
}

# The record a lock holder writes on taking the lock: its pid, then since when
# it holds it, as epoch seconds and as a local timestamp. One line, so that a
# reader gets all of it or none of it.
ah_hooks_holder_record() {
  printf '%s %s %s\n' "$$" "$(date +%s)" "$(date '+%Y-%m-%dT%H:%M:%S%z')"
}

# The process holding flock(2) on file $1, from the kernel's lock table: the
# owner of a granted FLOCK on that inode (a waiter's line starts with `->`).
# Linux only; elsewhere, or when the table cannot be read, nothing.
#
# /proc/locks lines are `<n>: FLOCK  ADVISORY  WRITE <pid> <maj>:<min>:<inode> 0 EOF`
# (https://man7.org/linux/man-pages/man5/proc_locks.5.html). The inode alone is
# matched: the lock file of another filesystem with the same inode number would
# have to be flocked at the same moment to be mistaken for this one.
ah_hooks_flock_holder_pid() {
  local inode
  [ -r /proc/locks ] || return 0
  # shellcheck disable=SC2012 # `ls -di` is the portable way to read an inode.
  inode="$(ls -di "$1" 2>/dev/null | awk '{ print $1 }')" || return 0
  [ -n "$inode" ] || return 0
  awk -v inode="$inode" '$2 == "FLOCK" { n = split($6, dev, ":"); if (n == 3 && dev[3] == inode) { print $5; exit } }' /proc/locks 2>/dev/null || true
}

# Describe lock holder $1 (a pid, or empty when unknown) for a timeout message:
# `process <pid> (<command line>), holding it since <time>`. $2 is the time the
# holder recorded taking the lock; without one, the process's start time is
# the nearest bound. Every part that cannot be read is said to be unknown
# rather than guessed.
ah_hooks_describe_holder() {
  local pid="$1" since="$2" command started
  case "$pid" in '' | *[!0-9]*)
    printf 'held by a process that cannot be identified'
    return 0
    ;;
  esac
  if ! ah_hooks_process_exists "$pid"; then
    printf 'held by process %s, which is no longer running (a process that inherited its lock may still hold it)' "$pid"
    return 0
  fi
  command=""
  if [ -r "/proc/$pid/cmdline" ]; then
    command="$(tr '\0' ' ' <"/proc/$pid/cmdline" 2>/dev/null | sed 's/ *$//')" || command=""
  fi
  [ -n "$command" ] || command="$(ps -o args= -p "$pid" 2>/dev/null | sed 's/^ *//; s/ *$//')" || command=""
  printf 'held by process %s (%s)' "$pid" "${command:-command line unreadable}"
  if [ -n "$since" ]; then
    printf ', holding it since %s' "$since"
  else
    # UTC, as in `ah_hooks_process_start_epoch`: unambiguous in the hour that
    # repeats when daylight saving time ends.
    started="$(TZ=UTC0 LC_ALL=C ps -o lstart= -p "$pid" 2>/dev/null | sed 's/^ *//; s/ *$//')" || started=""
    [ -z "$started" ] || started="$started UTC"
    printf ', running since %s' "${started:-an unknown time}"
  fi
}

# Print the epoch second process $1 started in (rounded down), or nothing when
# it cannot be told.
#
#   * Linux: field 22 of /proc/<pid>/stat, `starttime`, is clock ticks since
#     boot, and `btime` in /proc/stat is the boot time in epoch seconds
#     (https://man7.org/linux/man-pages/man5/proc_pid_stat.5.html,
#     https://man7.org/linux/man-pages/man5/proc_stat.5.html). The fields are
#     counted after the last `)`, since the command name in field 2 may hold
#     spaces and parentheses. Ticks per second are `getconf CLK_TCK`.
#   * Elsewhere (macOS, BSD; or AH_GIT_HOOKS_START_TIME_TOOL=ps, which the tests
#     use to cover this branch on Linux): `ps -o lstart= -p <pid>`, which BSD ps
#     (macOS's ps(1): "lstart  time started") and procps alike print as
#     `Thu Nov  6 10:00:00 2026` in the C locale, in the time zone TZ names,
#     which is UTC here for both ps and date (see below). BSD date(1) parses it
#     with `-j -f`, GNU date with `-d`. `etimes` is procps-only, so it is not
#     used.
ah_hooks_process_start_epoch() {
  local pid="$1" boot ticks started
  case "$pid" in '' | *[!0-9]*) return 0 ;; esac
  if [ "${AH_GIT_HOOKS_START_TIME_TOOL:-}" != ps ] && [ -r "/proc/$pid/stat" ] && [ -r /proc/stat ]; then
    # Field 22 overall is the 20th after the last `)` (field 3, the state, is
    # the first); `.*` is greedy, so the `sub` removes through the last one.
    started="$(awk '{ sub(/.*\)/, ""); print $20 }' "/proc/$pid/stat" 2>/dev/null)" || return 0
    boot="$(awk '$1 == "btime" { print $2; exit }' /proc/stat 2>/dev/null)" || return 0
    ticks="$(getconf CLK_TCK 2>/dev/null)" || return 0
    case "$started$boot$ticks" in '' | *[!0-9]*) return 0 ;; esac
    [ "$ticks" -gt 0 ] || return 0
    printf '%s\n' $((boot + started / ticks))
    return 0
  fi
  # In UTC, both ps and date: local time repeats an hour when daylight saving
  # time ends, and a start inside it would read as either of two times an hour
  # apart (GNU date takes the first). TZ=UTC0 is POSIX's spelling, which needs
  # no zoneinfo.
  started="$(TZ=UTC0 LC_ALL=C ps -o lstart= -p "$pid" 2>/dev/null | sed 's/^ *//; s/ *$//')" || return 0
  [ -n "$started" ] || return 0
  # BSD first: GNU date rejects `-j`, while BSD date would take `-d` as another option.
  started="$(TZ=UTC0 LC_ALL=C date -j -f '%a %b %e %T %Y' "$started" +%s 2>/dev/null ||
    TZ=UTC0 LC_ALL=C date -d "$started" +%s 2>/dev/null)" || return 0
  case "$started" in '' | *[!0-9]*) return 0 ;; esac
  printf '%s\n' "$started"
}

# Print the epoch second file $1 was last modified in, or nothing. GNU stat
# first (the dev shell's coreutils, on macOS as well), then BSD stat.
ah_hooks_file_mtime() {
  local mtime
  mtime="$(stat -c %Y -- "$1" 2>/dev/null || stat -f %m -- "$1" 2>/dev/null)" || return 0
  case "$mtime" in '' | *[!0-9]*) return 0 ;; esac
  printf '%s\n' "$mtime"
}

# Whether process $1 started no later than epoch second $2 (+ $3 seconds of
# slack, default 0). When the start time or $2 cannot be read, the answer is
# yes: the callers only ever use a "no" to rule a stale record out, so an
# unknown errs on the side of believing it.
ah_hooks_started_by() {
  local pid="$1" when="$2" slack="${3:-0}" started
  case "$when" in '' | *[!0-9]*) return 0 ;; esac
  started="$(ah_hooks_process_start_epoch "$pid")"
  [ -n "$started" ] || return 0
  [ "$started" -le $((when + slack)) ]
}

# The holder of the flock lock file $1, described.
#
# The kernel's lock table names the process that called flock(2), which is
# authoritative while that process runs: `flock <file> <command>` keeps it
# running, and so does any other program that locks the file itself. This
# script locks an inherited descriptor with `flock -w <n> 9`, though, and that
# flock(1) process exits at once, leaving the table naming a dead pid while the
# script holds the lock. So a live pid from the table wins; otherwise the record
# the holder wrote on taking the lock, when the process it names still runs (an
# installer holds the lock until it exits, so a live recorded installer is the
# holder). The record's time is used only for the process it names.
#
# A record outlives its writer (one killed by SIGKILL, or followed by a holder
# that writes none), and its pid may since name an unrelated process. A process
# that started after the record was written did not write it, so the record is
# believed only for a process that started no later than its time.
ah_hooks_describe_flock_holder() {
  local file="$1" table_pid record_pid="" record_epoch="" record_since=""
  read -r record_pid record_epoch record_since <"$file" 2>/dev/null || true
  case "$record_pid" in *[!0-9]*) record_pid="" ;; esac
  # A second's slack: `ps -o lstart` and `date` both round down to the second.
  if [ -n "$record_pid" ] && ! ah_hooks_started_by "$record_pid" "$record_epoch" 1; then
    record_pid=""
  fi
  table_pid="$(ah_hooks_flock_holder_pid "$file")"
  if [ -n "$table_pid" ] && ah_hooks_process_exists "$table_pid"; then
    [ "$table_pid" = "$record_pid" ] || record_since=""
    ah_hooks_describe_holder "$table_pid" "$record_since"
  elif [ -n "$record_pid" ] && ah_hooks_process_exists "$record_pid"; then
    ah_hooks_describe_holder "$record_pid" "$record_since"
  else
    # Neither names a running process: an installer that writes no record (one
    # from before the record existed) holds it through a descriptor.
    printf 'held by a process that cannot be identified (it recorded nothing; look for another scripts/install-git-hooks.sh, or a process with %s open)' "$file"
  fi
}

# Take the install lock of this repository, waiting at most
# AH_GIT_HOOKS_LOCK_TIMEOUT seconds (default 30). It lives in the git common
# directory, which every worktree shares and which prek never treats as a hook.
# On a timeout the install fails, and the message says who holds the lock: its
# pid, its command line where it can be read, and since when.
#
# Two locks, taken in this order: flock(1) where it exists, then a directory.
# flock is the one that cannot go stale: the kernel releases it when the holder
# dies, however it dies. The dev shell carries util-linux's flock on every
# platform (nix/flock-only.nix), so macOS has it there as well. The descriptor
# (9) stays open until the lock is released; `main` closes it for the commands
# it runs, so a long-lived descendant cannot keep it held. The holder writes
# `ah_hooks_holder_record` into the lock file once it has the lock, for the
# timeout message of whoever waits next. Why the directory is taken as well,
# and why in that order, is below ("BOTH locks").
#
# Without flock(1) (a shell other than the dev shell, Git for Windows without
# it), or with AH_GIT_HOOKS_LOCK_TOOL=mkdir (the tests use that to cover this
# branch on Linux), the directory is the only lock: mkdir(2) is atomic on every
# platform this runs on, MSYS included. The holder records its pid in it (and
# `since`, the rest of its holder record) and removes it on exit; a directory
# whose recorded process is gone (the holder was SIGKILLed) is stale and is
# taken over. So is one that names no process a few seconds after a waiter
# first saw it: mkdir and the pid write are two steps, a holder killed between
# them names no one, and without this every later install would wait out the
# timeout and fail. A process is gone only when neither `kill -0` nor ps(1)
# sees it: `kill -0` also fails (EPERM) for a live process of another user, in
# a repository shared between accounts. A pid reused by an unrelated process
# keeps the lock held; the timeout message names the directory to remove. Two
# waiters taking over the same stale lock at the same instant can both
# proceed; the stranded-shim cleanup repairs what that race could leave, so
# this is not made heavier to close it.
#
# BOTH locks, where flock(1) exists. Installers of three generations share a
# hooks directory while the fleet moves to flock: those from before 99d38376bb
# take no lock, those from 99d38376bb on take flock where it exists and only the
# mkdir lock where it does not, and this one. An old installer with flock takes
# only the flock lock and one without takes only the mkdir lock, so an installer
# that took one kind would run beside an old one of the other kind. Taking both
# excludes each: the flock lock keeps out the first, the directory the second.
# (The lockless ones are excluded by nothing; `ah_hooks_remove_stranded_shims`
# repairs what a race with one leaves.)
#
# When to drop the mkdir lock where flock exists (manager, 2026-11-06): two
# pins after every host's dev shell has the flock installer (ebec3ccd5f or
# later, with nix/flock-only.nix). Until then both are taken. Dropping it
# leaves the mkdir lock as the fallback for a shell without flock, and removes
# the second wait, the stale-directory takeover where flock is held, and the
# takeover race noted above. Tracked in
# issues/2026-11-06-drop-the-installers-mkdir-lock-once-the-fleet-has-the-flock-installer.org.
#
# The order is always flock, then the directory, and that is what rules out a
# deadlock. A cycle needs a process that holds one lock while it waits for the
# other. An old installer takes only one lock, so it waits for nothing while it
# holds it, and finishes. Two of these take them in the same order, so the one
# holding the directory already holds flock and waits for nothing. Every wait
# is therefore on a holder that is not itself waiting, or is waiting only on
# such a holder.
#
# AH_GIT_HOOKS_LOCK_TIMEOUT bounds the two waits together, not each: the
# deadline is fixed before the first, and the second gets what is left. A
# timeout in either names that lock's holder. Both are released on exit,
# however the run ends (`ah_hooks_cleanup`; a SIGKILLed holder leaves the
# directory, which the next install takes over as stale, and the kernel
# releases its flock).
#
# A lock that cannot be created at all (a read-only git directory) is not an
# error: there is then nothing to serialise against that this script could fix.

# How long a lock directory may name no holder before it counts as abandoned.
readonly AH_HOOKS_LOCK_UNOWNED_GRACE=3

ah_hooks_lock() {
  local common timeout lock_file lock_dir holder since deadline unowned_since=
  common="$(git rev-parse --path-format=absolute --git-common-dir 2>/dev/null)" || return 0
  [ -d "$common" ] || return 0
  timeout="${AH_GIT_HOOKS_LOCK_TIMEOUT:-30}"
  case "$timeout" in '' | *[!0-9]*) die "AH_GIT_HOOKS_LOCK_TIMEOUT must be a whole number of seconds, not '$timeout'" ;; esac
  deadline=$((SECONDS + timeout))

  lock_file="$common/ah-install-git-hooks.lock"
  # The braces scope `2>/dev/null` to the open: on `exec` itself it would
  # silence this script's stderr for the rest of the run. `>>`, not `>`: the
  # file is the lock, and truncating it before holding it would erase the
  # holder's record under the holder. An unopenable file leaves the mkdir lock.
  if [ "${AH_GIT_HOOKS_LOCK_TOOL:-}" != mkdir ] && command -v flock >/dev/null 2>&1 &&
    { exec 9>>"$lock_file"; } 2>/dev/null; then
    flock -w "$timeout" 9 ||
      die "another hook install of this repository still holds $lock_file after ${timeout}s: $(ah_hooks_describe_flock_holder "$lock_file"). The hooks were left as they are. Retry once it finishes (scripts/install-git-hooks.sh, or re-enter the dev shell)."
    ah_hooks_lock_flocked=1
    ah_hooks_lock_held=1
    ah_hooks_holder_record >"$lock_file" 2>/dev/null || true
  fi

  lock_dir="$common/ah-install-git-hooks.lock.d"
  [ -w "$common" ] || return 0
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
      since=""
      [ -z "$holder" ] || since="$(awk '{ print $2 }' "$lock_dir/since" 2>/dev/null || true)"
      die "another hook install of this repository still holds $lock_dir after ${timeout}s: $(ah_hooks_describe_holder "$holder" "$since"). The hooks were left as they are. Retry once it finishes, or remove that directory if no install is running."
    fi
    sleep 0.1 2>/dev/null || sleep 1
  done
  ah_hooks_lock_dir="$lock_dir"
  ah_hooks_lock_held=1
  printf '%s\n' "$$" >"$lock_dir/pid" || true
  # `pid` alone stays a bare pid: older installers read it as one.
  ah_hooks_holder_record | awk '{ print $2, $3 }' >"$lock_dir/since" 2>/dev/null || true
  return 0
}

# --- Atomic install -----------------------------------------------------------
#
# See "Writing the hooks atomically" in the header.

# The ID line prek puts in every shim it writes, and what it looks for to tell
# its own hook from somebody else's (`is_our_script` in
# crates/prek/src/cli/install.rs; prek 0.3.11 has no earlier IDs).
readonly AH_PREK_SHIM_ID=182c10f181da4464a3eec51b83331688

# The scratch git directory prek writes into, removed on exit; empty when none.
ah_hooks_scratch_dir=""

ah_hooks_remove_scratch() {
  [ -n "$ah_hooks_scratch_dir" ] || return 0
  rm -rf -- "${ah_hooks_scratch_dir:?}"
  ah_hooks_scratch_dir=""
}

# Remove every scratch directory in the hooks directory $1 that a killed install
# left: a real directory (not a symlink) named as `ah_hooks_install_atomically`
# names one, `.ah-install.<pid>.XXXXXX` with mktemp's six-character suffix
# (`ah_hooks_is_mktemp_suffix`), whose pid is gone. Any other name is not the
# installer's and is left alone. A live pid's directory is kept, which an
# install racing this one outside the lock (a shell using the other kind of
# lock) may still be using.
ah_hooks_remove_stale_scratch() {
  local dir rest pid
  for dir in "$1"/.ah-install.*; do
    [ -d "$dir" ] && [ ! -L "$dir" ] || continue
    [ "$dir" != "$ah_hooks_scratch_dir" ] || continue
    rest="${dir##*/.ah-install.}"
    pid="${rest%%.*}"
    [ "$pid" != "$rest" ] || continue
    ah_hooks_is_mktemp_suffix "${rest#*.}" || continue
    case "$pid" in '' | *[!0-9]*) continue ;; esac
    ah_hooks_process_exists "$pid" && continue
    rm -rf -- "${dir:?}"
  done
  return 0
}

# Remove every wrap temporary in the hooks directory $1 that a killed install
# left behind: a regular file directly in it, named `*.ah-wrap.*`, last written
# over an hour ago, whose writer is gone. Nothing else is touched -- not a
# directory, a symlink, a file in a scratch directory, nor any other name.
#
# What a wrap temporary is. `main` writes each wrapper it re-renders to a
# temporary beside the slot and renames it over the slot; a run killed between
# the two leaves the temporary there for good. Since this change its name is
# `<hook>.ah-wrap.<pid>.XXXXXX`, the writer's pid then mktemp's suffix. Older
# installers named it `<hook>.ah-wrap.XXXXXX` (mktemp's suffix has no dot), and
# those from before 99d38376bb, which stopped it, wrapped their own leftovers into
# `<hook>.ah-wrap.A.ah-wrap.B`. The part after the last `.ah-wrap.` tells them
# apart: `<digits>.<suffix>` names a pid, a bare `<suffix>` names none, and
# anything else is left alone. A suffix is what mktemp(1) puts for `XXXXXX`:
# exactly six letters or digits, in GNU and BSD mktemp alike. So a file of
# somebody else's that merely has `.ah-wrap.` in its name (`pre-commit.ah-wrap.bak`,
# `pre-commit.ah-wrap.my-copy`) is not taken for a temporary.
#
# When its writer is gone. A temporary lives for the moment between its mktemp
# and its rename -- milliseconds -- so one an hour old was not written by a run
# that is still going to rename it. The age is the primary rule; the second
# condition makes it safe against a writer that is somehow still running:
#
#   * one that names a pid is removed only when its writer no longer runs
#     (`ah_hooks_wrap_temp_writer_alive`): no process has that pid
#     (`ah_hooks_process_exists`, so another user's live process counts as
#     running), or the one that has it started after the temporary was last
#     written, so it is a later process that reused the pid. When the start time
#     cannot be read, the process counts as the writer, which errs on the side
#     of keeping;
#   * one that names none is removed only when this install holds the install
#     lock (`ah_hooks_lock_held`), the rule for a temporary whose writer cannot
#     be asked. Every installer that wrote one and locks at all takes the flock
#     lock or the mkdir lock, and this one holds both where flock exists, so
#     none of those is mid-write now. Where this one holds only the mkdir lock
#     (no flock), an old flock-only installer, and anywhere the lockless ones
#     from before 99d38376bb, are excluded by the age alone: their temporaries,
#     too, last only milliseconds.
#
# `-mmin +60` is in GNU and BSD find alike; `-print0` keeps a name containing
# a newline from being split into two paths.
readonly AH_HOOKS_STALE_WRAP_MINUTES=60

ah_hooks_is_mktemp_suffix() {
  case "$1" in [A-Za-z0-9][A-Za-z0-9][A-Za-z0-9][A-Za-z0-9][A-Za-z0-9][A-Za-z0-9]) return 0 ;; esac
  return 1
}

# Whether the writer of wrap temporary $2, which names pid $1, may still be
# running: that pid is alive AND the process started no later than the
# temporary's mtime (`ah_hooks_process_start_epoch`, `ah_hooks_file_mtime`).
# Both are whole seconds rounded down, and a writer creates its temporary after
# it starts, so no slack is needed. Either time unknown: alive.
ah_hooks_wrap_temp_writer_alive() {
  local pid="$1" file="$2" mtime
  ah_hooks_process_exists "$pid" || return 1
  mtime="$(ah_hooks_file_mtime "$file")"
  [ -n "$mtime" ] || return 0
  ah_hooks_started_by "$pid" "$mtime"
}

ah_hooks_remove_stale_wrap_temps() {
  local hooks_dir="$1" file name suffix pid
  [ -d "$hooks_dir" ] || return 0
  while IFS= read -r -d '' file; do
    name="${file##*/}"
    suffix="${name##*.ah-wrap.}"
    case "$suffix" in
    *.*)
      pid="${suffix%%.*}"
      suffix="${suffix#*.}"
      case "$pid" in '' | *[!0-9]*) continue ;; esac
      ah_hooks_is_mktemp_suffix "$suffix" || continue
      ! ah_hooks_wrap_temp_writer_alive "$pid" "$file" || continue
      ;;
    *)
      ah_hooks_is_mktemp_suffix "$suffix" || continue
      [ -n "$ah_hooks_lock_held" ] || continue
      ;;
    esac
    rm -f -- "$file" || continue
    echo 1>&2 "install-git-hooks: removed .git/hooks/$name (a wrap temporary left by an install that was killed)"
  done < <(find "$hooks_dir" -mindepth 1 -maxdepth 1 -type f -name '*.ah-wrap.*' -mmin "+$AH_HOOKS_STALE_WRAP_MINUTES" -print0 2>/dev/null)
  return 0
}

# Whether prek would install into this repository's hooks directory at all.
# `prek install` refuses when core.hooksPath is set only outside the repository
# (global or system config): git then runs hooks from that shared directory,
# and installing there would write into somebody else's hooks. `--git-dir`,
# which this script passes, skips that check, so it is made here instead, the
# way prek makes it (`has_hooks_path_set` / `has_repo_hooks_path_set` in
# crates/prek/src/git.rs). `--worktree` fails where worktree config is not
# enabled; that is "not set there".
#
# Both prek's way: a key is "set" when git finds it, empty value included (an
# empty core.hooksPath still redirects the hooks; see `ah_hooks_hooks_path_is_empty`),
# and `--includes` is passed at every scope, so a repository that sets it through
# `include.path` / `includeIf` in its own config owns it. git follows includes
# by default only when no scope is named.
ah_hooks_hooks_path_is_ours() {
  git config --includes --get core.hooksPath >/dev/null 2>&1 || return 0
  git config --includes --local --get core.hooksPath >/dev/null 2>&1 && return 0
  git config --includes --worktree --get core.hooksPath >/dev/null 2>&1 && return 0
  return 1
}

# Whether this run is CI's. GITHUB_ACTIONS, not CI: the dev shell exports CI=1
# for everyone (as scripts/hooks/clippy-push-gate.py notes), so CI says nothing
# about who is running this. Everything that is not CI is a developer's run,
# whether or not stderr is a terminal: the dev shell runs this from direnv, from
# `nix develop -c`, from an IDE's or an agent's shell, and most of those have no
# terminal while a developer still reads what they print.
ah_hooks_in_ci() { [ -n "${GITHUB_ACTIONS:-}" ]; }

# Report a core.hooksPath set outside this repository (see
# `ah_hooks_hooks_path_is_ours`), LOUDLY, on stderr: git then runs the hooks of
# that directory for this repository, and none of its own. Names the scope,
# where it is set and its value, and the command that removes it from there:
#
#   * global, set in the global file itself: `git config --global --unset-all
#     core.hooksPath` (`--unset-all`, which also works when the key is set
#     more than once);
#   * set by a file the global file includes, or in the system file:
#     `git config --file <that file> --unset-all core.hooksPath`, since
#     `--global` cannot reach an included file, and `sudo git config --system`
#     (the system file usually needs root) would drop GIT_CONFIG_SYSTEM and may
#     run another git with another system file;
#   * command scope (`git -c`, GIT_CONFIG_COUNT/KEY_n/VALUE_n or
#     GIT_CONFIG_PARAMETERS in the environment): the variables to unset.
#
# One fix for every place it is set, not only the one git uses: the global
# file and a file it includes can both set it, and removing the value in
# effect leaves the other one in effect. A path in a fix is shell-quoted, so
# the line can be copied whatever the path holds.
#
# The first fix offered is a core.hooksPath of this repository's own (`git
# config --local core.hooksPath <its hooks directory>`): it needs no sudo, no
# write to a generated file, and leaves the setting in place for every other
# repository. The commands that remove the setting follow. A file that cannot
# be written (home-manager and NixOS generate the global and system files as
# read-only store links) is fixed at its source; the message says so.

# Quote $1 for a POSIX shell, so that a command naming it can be copied and run
# whatever the path holds: single quotes, each `'` in it as `'\''`.
ah_hooks_shell_quote() {
  local quote="'" escaped="'\\''"
  printf "'%s'" "${1//"$quote"/"$escaped"}"
}

# The command that removes core.hooksPath from where record ($1 scope, $2
# origin) says it is set, as described above.
ah_hooks_hooks_path_fix() {
  local scope="$1" origin="$2" file="" own="" own_scope_origin
  case "$origin" in file:*) file="${origin#file:}" ;; esac
  case "$scope" in
  global | system)
    if [ -z "$file" ]; then
      printf 'remove core.hooksPath from %s' "$origin"
      return 0
    fi
    # Set in the scope's own file, or in a file it includes? `--<scope>`
    # without `--includes` reads only the scope's own file.
    while IFS= read -r -d '' own_scope_origin && IFS= read -r -d '' _; do
      [ "$own_scope_origin" != "$origin" ] || own=1
    done < <(git config -z "--$scope" --show-origin --get-all core.hooksPath 2>/dev/null)
    if [ -n "$own" ] && [ "$scope" = global ]; then
      printf 'git config --global --unset-all core.hooksPath'
    else
      # The system file by name, not `--system`: `sudo` drops GIT_CONFIG_SYSTEM
      # and may find another git whose system file is another one.
      [ -w "$file" ] || [ ! -e "$file" ] || [ "$scope" != system ] || printf 'sudo '
      printf 'git config --file %s --unset-all core.hooksPath' "$(ah_hooks_shell_quote "$file")"
    fi
    ;;
  command)
    printf 'unset the variables that set it (GIT_CONFIG_COUNT with GIT_CONFIG_KEY_<n>/GIT_CONFIG_VALUE_<n>, or GIT_CONFIG_PARAMETERS), or drop the `git -c core.hooksPath=...` that passes it'
    ;;
  *)
    printf 'remove core.hooksPath from %s' "${origin:-the configuration that sets it}"
    ;;
  esac
}

ah_hooks_report_hooks_path_outside() {
  local scope origin value record fix fixes=() files=() file seen level local_hooks
  local last_scope="" last_origin="" last_value=""
  # Every place it is set, each with its own fix: removing only the value git
  # uses would leave the next one in effect. `-z` because without it git
  # C-quotes an origin naming a path with a quote, a backslash or a non-ASCII
  # byte, and a value may hold a tab.
  while IFS= read -r -d '' scope && IFS= read -r -d '' origin && IFS= read -r -d '' value; do
    last_scope="$scope" last_origin="$origin" last_value="$value"
    fix="$(ah_hooks_hooks_path_fix "$scope" "$origin")"
    seen=""
    for record in "${fixes[@]}"; do [ "$record" != "$fix" ] || seen=1; done
    [ -n "$seen" ] || fixes+=("$fix")
    case "$origin" in file:*) files+=("${origin#file:}") ;; esac
  done < <(git config -z --includes --show-scope --show-origin --get-all core.hooksPath 2>/dev/null)
  scope="$last_scope" origin="$last_origin" value="$last_value"
  [ "${#fixes[@]}" -gt 0 ] || fixes=("remove core.hooksPath from the configuration that sets it")
  level=WARNING
  ! ah_hooks_in_ci || level=ERROR
  local_hooks="$(cd "$(git rev-parse --path-format=absolute --git-common-dir 2>/dev/null)" 2>/dev/null && pwd -P)/hooks"
  {
    echo "install-git-hooks: ========================================================================"
    echo "install-git-hooks: $level: THIS REPOSITORY'S GIT HOOKS ARE BYPASSED."
    echo "install-git-hooks: core.hooksPath is set in the ${scope:-unknown} git configuration (${origin:-origin unknown}) to '$value'."
    if [ -z "$value" ]; then
      echo "install-git-hooks: An empty value names no directory: git runs no hook at all, in any repository."
    else
      echo "install-git-hooks: git runs the hooks in that directory for every repository, and none of this one's."
    fi
    echo "install-git-hooks: No commit or push here runs the checks in .pre-commit-config.yaml."
    echo "install-git-hooks: No hooks were installed: writing them into a directory other repositories share would run them there too."
    echo "install-git-hooks: To fix it, give this repository its own hooks directory (no sudo needed; other repositories keep the setting):"
    echo "install-git-hooks:     git config --local core.hooksPath $(ah_hooks_shell_quote "$local_hooks")"
    echo "install-git-hooks: or remove the setting:"
    for fix in "${fixes[@]}"; do
      echo "install-git-hooks:     $fix"
    done
    for file in "${files[@]}"; do
      if [ -e "$file" ] && [ ! -w "$file" ]; then
        echo "install-git-hooks:   ($file cannot be written: if home-manager or NixOS generates it, remove the setting from that configuration instead.)"
      fi
    done
    echo "install-git-hooks: then re-enter the dev shell, or run scripts/install-git-hooks.sh."
    echo "install-git-hooks: ========================================================================"
  } >&2
}

# The warning, and in CI the failure, for a core.hooksPath set outside this
# repository. Both branches of `main` that meet one end here, so a developer
# and CI get the same answer whichever of them ran.
ah_hooks_fail_on_hooks_path_outside() {
  ah_hooks_report_hooks_path_outside
  ! ah_hooks_in_ci || die "core.hooksPath is set outside this repository, and this is CI (GITHUB_ACTIONS is set): failing rather than running without this repository's hooks."
}

# Whether core.hooksPath is set to the empty string. git then resolves the hooks
# directory to no directory of this repository (`git rev-parse --git-path hooks`
# answers the work tree, or `/`), and prek refuses to install there
# (`get_git_hooks_dir` in crates/prek/src/git.rs), which `--git-dir` would skip.
ah_hooks_hooks_path_is_empty() {
  local value
  value="$(git config --includes --get core.hooksPath 2>/dev/null)" || return 1
  [ -z "$value" ]
}

# Put the finished hook $1 into slot $2, treating what is already there as
# `prek install` would ($3 non-empty for `-f`/`--overwrite`), except that the
# write is a rename, and that nothing is deleted or overwritten unless it is a
# generated shim by the strict match (`ah_hooks_is_generated_shim`):
#
#   * without `-f`, a hook that is not prek's (a hand-written hook, a Reprobuild
#     dispatcher) is first moved to `<slot>.legacy`, where prek runs it after
#     its own hooks ("migration mode"), which is what the Reprobuild handoff and
#     the stranded-shim cleanup expect to find afterwards;
#   * with `-f`, prek replaces the slot and removes `<slot>.legacy`. Here a
#     generated shim at `.legacy` is removed, a dispatcher there is left for the
#     handoff, and anything else is moved to `<slot>.legacy.<n>`, a name prek
#     does not run; a hook of the user's in the slot is moved there too.
#
# Where the move would overwrite a `.legacy` that is not a generated shim (a hook
# of the user's moved aside earlier), the slot's hook goes to `<slot>.legacy.<n>`
# instead (`ah_hooks_unused_name`), and the installer says so: prek runs only
# `.legacy`. The exception is a dispatcher, which the handoff puts back from
# either name.
#
# Deliberate differences from prek beyond that:
#
#   * an EMPTY slot is replaced, not moved. It carries no hook, and an empty slot
#     is what a concurrent bare `prek install` leaves between its truncate and
#     its write; moving it to `.legacy` is precisely how that write would be
#     stranded there. Replaced, the other install's write lands in the unlinked
#     file instead;
#   * python pre-commit's generated shim, recognised by its whole template
#     (`ah_hooks_is_python_pre_commit_shim`), is replaced too: moved, it would
#     overwrite whatever `.legacy` holds. A hook that only resembles it is moved,
#     as any foreign hook is;
#   * prek replaces any file holding its ID. Only prek's unchanged shim and an
#     unchanged wrapper (`ah_hooks_is_wrapper`: byte for byte a rendering of the
#     current template or an earlier one) are replaced here; another file with
#     prek's ID (a hook of the user's edited from prek's shim, or from the
#     wrapper) is moved to `<slot>.legacy.<n>`, never to `.legacy`, where prek
#     would refuse a file carrying its own ID and fail every commit.
ah_hooks_place_hook() {
  local finished="$1" slot="$2" overwrite="$3" legacy="$2.legacy" name aside to why kind replaced_python=""
  name="$(basename "$slot")"
  if [ -n "$overwrite" ] && ah_hooks_exists "$legacy"; then
    if ah_hooks_is_generated_shim "$legacy"; then
      rm -f -- "$legacy" || {
        echo 1>&2 "install-git-hooks: cannot remove $legacy"
        return 1
      }
    elif ! ah_hooks_is_dispatcher "$legacy"; then
      aside="$(ah_hooks_unused_name "$legacy" numbered)"
      ah_hooks_move_aside "$legacy" "$aside" \
        "-f: moved .git/hooks/$name.legacy to $(basename "$aside") rather than delete it ($(ah_hooks_not_generated_reason "$legacy")); prek no longer runs it." || return 1
    fi
  fi

  if ! ah_hooks_exists "$slot" || { [ -f "$slot" ] && [ ! -L "$slot" ] && [ ! -s "$slot" ]; }; then
    : # Nothing there, or empty: replaced (see above).
  elif [ ! -L "$slot" ] && ah_hooks_is_python_pre_commit_shim "$slot"; then
    replaced_python=1
  elif ah_hooks_is_generated_shim "$slot"; then
    : # prek's unchanged shim or the wrapper: replaced, as prek replaces its own.
  else
    # What the slot holds decides where it may go: `.legacy`, the name prek
    # runs, or only a numbered name prek does not run.
    if ah_hooks_is_dispatcher "$slot"; then
      kind=dispatcher
    elif [ -n "$overwrite" ]; then
      kind=overwrite
    elif ah_hooks_has_wrapper_marker "$slot"; then
      kind=wrapper
    elif grep -qF "$AH_PREK_SHIM_ID" "$slot" 2>/dev/null; then
      kind=prek-id
    else
      kind=foreign
    fi
    if { [ "$kind" = dispatcher ] || [ "$kind" = foreign ]; } &&
      { ! ah_hooks_exists "$legacy" || ah_hooks_is_generated_shim "$legacy"; }; then
      # prek's own move, and prek's own message on prek's stream (`install_hook_script`).
      if mv -f -- "$slot" "$legacy" 2>/dev/null; then
        echo "Hook already exists at \`$slot\`, moved it to \`$legacy\`"
      elif [ -e "$slot" ]; then
        echo 1>&2 "install-git-hooks: cannot move $slot aside to $legacy"
        return 1
      fi
      # Gone already: another install moved it. The slot is free either way.
    else
      aside="$(ah_hooks_unused_name "$legacy" numbered)"
      to="$(basename "$aside")"
      case "$kind" in
      dispatcher) why="" ;; # The handoff puts it back and says so.
      overwrite) why="-f: moved .git/hooks/$name to $to rather than overwrite it ($(ah_hooks_not_generated_reason "$slot")); prek does not run $to." ;;
      wrapper) why="moved .git/hooks/$name to $to rather than overwrite it (it carries the dev-shell wrapper's marker but is not a wrapper this installer renders, so it may be your own hook); prek does not run $to." ;;
      prek-id) why="moved .git/hooks/$name to $to rather than overwrite it (it carries prek's ID but is not prek's unchanged shim, so it may be your own hook; at $name.legacy prek would refuse it); prek does not run $to." ;;
      *) why="moved .git/hooks/$name to $to, not $name.legacy, which holds a hook that is not a generated shim and is kept; prek does not run $to." ;;
      esac
      ah_hooks_move_aside "$slot" "$aside" "$why" || return 1
    fi
  fi
  # An unchanged hook is left alone, but only an executable one: prek sets the
  # mode of every shim it writes, so an install has always repaired a slot that
  # lost its executable bit, which git otherwise skips with a mere hint.
  if [ -x "$slot" ] && cmp -s "$finished" "$slot"; then
    rm -f -- "$finished"
    return 0
  fi
  # rename(2): git, prek and any other install see the old hook or the new one,
  # never part of either. A hook running right now keeps the file it opened.
  mv -f -- "$finished" "$slot" || {
    echo 1>&2 "install-git-hooks: cannot rename the new hook into $slot"
    return 1
  }
  [ -z "$replaced_python" ] ||
    echo 1>&2 "install-git-hooks: removed python pre-commit's generated shim from .git/hooks/$name (the dev-shell wrapper replaces it; moved to $name.legacy it would run the hooks a second time)"
}

# Move hook file $1 to the unused name $2 (`ah_hooks_unused_name`) and, when $3
# is non-empty, say so in one line. A file another install moved first is no
# failure: the slot is free either way.
ah_hooks_move_aside() {
  if ! mv -- "$1" "$2" 2>/dev/null; then
    ah_hooks_exists "$1" || return 0
    echo 1>&2 "install-git-hooks: cannot move $1 aside to $2"
    return 1
  fi
  [ -z "${3:-}" ] || echo 1>&2 "install-git-hooks: $3"
}

# Run `prek install` with the arguments after $2 against a scratch git directory
# inside the hooks directory $1, wrap each shim it wrote there, and rename the
# wrappers into $1 (`ah_hooks_place_hook`; $2 is non-empty for `-f`). A failure
# returns non-zero after saying what failed, without exiting: `main` must still
# run the Reprobuild handoff, since a placement may already have moved a
# dispatcher to `.legacy`.
#
# The scratch directory is inside the hooks directory because rename(2) is
# atomic only within one filesystem, and core.hooksPath can put the hooks
# directory on another one than the git directory. It is a dot-directory, which
# no glob in this script, prek or git treats as a hook.
ah_hooks_install_atomically() {
  local hooks_dir="$1" overwrite="$2" scratch_hooks segment line shim name finished status=0
  shift 2
  # prek creates a missing hooks directory (`git init --template=` makes none,
  # nor does a core.hooksPath naming a new one); the scratch directory needs it
  # first.
  mkdir -p -- "$hooks_dir" || {
    echo 1>&2 "install-git-hooks: cannot create the hooks directory $hooks_dir"
    return 1
  }
  ah_hooks_scratch_dir="$(mktemp -d "$hooks_dir/.ah-install.$$.XXXXXX")" || {
    echo 1>&2 "install-git-hooks: cannot create a scratch directory in $hooks_dir"
    return 1
  }
  ah_hooks_remove_stale_scratch "$hooks_dir"
  scratch_hooks="$ah_hooks_scratch_dir/hooks"

  # prek names the files it wrote; say where they will be instead.
  prek install --git-dir "$ah_hooks_scratch_dir" "$@" 9>&- >"$ah_hooks_scratch_dir/stdout" || status=$?
  segment="/${ah_hooks_scratch_dir##*/}/hooks"
  while IFS= read -r line || [ -n "$line" ]; do
    printf '%s\n' "${line//"$segment"/}"
  done <"$ah_hooks_scratch_dir/stdout"
  if [ "$status" -ne 0 ]; then
    echo 1>&2 "install-git-hooks: prek install failed (status $status)"
    return "$status"
  fi

  while IFS= read -r shim; do
    [ -n "$shim" ] || continue
    name="$(basename "$shim")"
    # `.ah-wrap.` keeps the finished wrapper out of `prek_hook_files`.
    finished="$scratch_hooks/$name.ah-wrap.final"
    # A subshell, so that `die` in render_wrapper fails this hook, not the run.
    if ! (render_wrapper "$shim") >"$finished"; then
      echo 1>&2 "install-git-hooks: could not wrap the $name shim prek wrote"
      status=1
      continue
    fi
    chmod 755 "$finished"
    ah_hooks_place_hook "$finished" "$hooks_dir/$name" "$overwrite" || status=1
  done < <(prek_hook_files "$scratch_hooks")
  ah_hooks_remove_scratch
  return "$status"
}

# --- Configuration an older installer left behind ----------------------------
#
# The installer of ac352e2c0e wrote `submodule.recurse=true` followed by
# `push.recurseSubmodules=no` into the repository's local configuration, and
# 3365e7d7b2 stopped doing so: `submodule.recurse` also makes `git reset
# --hard`, `git checkout -- .` and `git restore .` discard uncommitted edits
# inside `platform`. A checkout whose dev shell ran the older installer still
# has the pair. The documented opt-in (docs/contributors/
# how-to-fix-pre-commit-issues.md, "Opting in to `submodule.recurse`") writes
# the same pair plus the marker `ah.submoduleRecurseOptIn=true`, which the old
# installer never wrote: with the marker the pair is deliberate and there is no
# notice, so an opted-in checkout is not told on every dev-shell entry.
# Without it the pair may still be deliberate (an opt-in made before the
# marker existed), so this only says what to run and never changes the
# configuration.
#
# Only exactly that pair, one value of each, in the local configuration: one
# key alone or another value is not what the old installer wrote. The marker
# counts in any scope, as any boolean spelling of true. Not in the
# nested installs (`ah_hooks_install_nested`), which the old installer skipped
# too, so a run prints the notice at most once.
ah_hooks_notice_old_submodule_recurse() {
  [ -z "${AH_GIT_HOOKS_NESTED:-}" ] || return 0
  local recurse push
  recurse="$(git config --local --get-all submodule.recurse 2>/dev/null)" || return 0
  push="$(git config --local --get-all push.recurseSubmodules 2>/dev/null)" || return 0
  [ "$recurse" = true ] && [ "$push" = no ] || return 0
  # An unset or unparsable marker reads as absent.
  [ "$(git config --type=bool --get ah.submoduleRecurseOptIn 2>/dev/null)" != true ] || return 0
  echo 1>&2 "install-git-hooks: this repository's git configuration has submodule.recurse=true with push.recurseSubmodules=no, probably left over from an older version of this installer (submodule.recurse also makes 'git reset --hard' discard uncommitted edits in submodules such as platform). Unless you opted in deliberately, remove it: git config --unset submodule.recurse (to keep it, mark the opt-in: git config --local ah.submoduleRecurseOptIn true)"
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

# --- prek install's arguments -----------------------------------------------
#
# The installer passes its arguments to `prek install` unchanged, and acts on
# two of them itself: `-f`/`--overwrite`, which `ah_hooks_place_hook` carries
# out, and a hook type (`-t`/`--hook-type`), after which the Reprobuild handoff
# prunes no chained shim (see its header). `--git-dir` is refused.
#
# So it must read them as prek does. prek parses with clap
# (crates/prek/src/cli/mod.rs, `InstallArgs` plus the `global = true` options
# of `GlobalArgs`, prek 0.3.11):
#
#   * Short options combine: `-ft pre-commit` is `-f -t pre-commit`. In a
#     cluster, an option that takes a value takes the rest of the cluster as
#     that value (`-tpre-commit`, `-t=pre-commit`), or the next argument when
#     it ends the cluster. Of `prek install`'s short options, `-t`
#     (--hook-type), `-c` (--config) and `-C` (--cd) take a value, so in `-tf`
#     or `-cf.yaml` the f is a value and not `-f`. `-f`, `-q`, `-v`, `-h` and
#     `-V` are flags.
#   * Long options that take a value: --hook-type, --config, --cd, --skip,
#     --color, --log-file and --git-dir, as `--opt value` or `--opt=value`.
#   * `--` ends the options; what follows are hook or project selectors.
#
# A value that starts with `-` (`--config -f`) is taken as the value here;
# clap refuses it, so prek fails that install either way.
#
# Sets ah_hooks_arg_overwrite and ah_hooks_arg_hook_type (non-empty when given).
ah_hooks_arg_overwrite=""
ah_hooks_arg_hook_type=""

ah_hooks_read_install_args() {
  local arg cluster option
  ah_hooks_arg_overwrite=""
  ah_hooks_arg_hook_type=""
  while [ $# -gt 0 ]; do
    arg="$1"
    shift
    case "$arg" in
    --) break ;;
    --overwrite) ah_hooks_arg_overwrite=1 ;;
    --hook-type=*) ah_hooks_arg_hook_type=1 ;;
    --hook-type)
      ah_hooks_arg_hook_type=1
      [ $# -eq 0 ] || shift
      ;;
    --git-dir | --git-dir=*) die "--git-dir is not supported: this script installs into the repository's own hooks directory" ;;
    --config | --cd | --skip | --color | --log-file) [ $# -eq 0 ] || shift ;;
    --*) ;;
    -?*)
      cluster="${arg#-}"
      while [ -n "$cluster" ]; do
        option="${cluster%"${cluster#?}"}"
        cluster="${cluster#?}"
        case "$option" in
        f) ah_hooks_arg_overwrite=1 ;;
        t | c | C)
          [ "$option" != t ] || ah_hooks_arg_hook_type=1
          # The value is the rest of the cluster, or else the next argument.
          [ -n "$cluster" ] || [ $# -eq 0 ] || shift
          cluster=""
          ;;
        esac
      done
      ;;
    esac
  done
  return 0
}

main() {
  command -v prek >/dev/null 2>&1 || die "prek is not on PATH; run this from the dev shell"
  command -v git >/dev/null 2>&1 || die "git is not on PATH"

  local pre_commit_hook hooks_dir config_types=1 overwrite='' install_status=0
  pre_commit_hook="$(git rev-parse --git-path hooks/pre-commit)" || die "not inside a git repository"
  ah_hooks_read_install_args "$@"
  [ -z "$ah_hooks_arg_hook_type" ] || config_types=
  overwrite="$ah_hooks_arg_overwrite"
  hooks_dir="$(dirname "$pre_commit_hook")"

  # Before anything that leaves state behind: the lock directory and the scratch
  # directory are removed however the run ends.
  trap ah_hooks_cleanup EXIT
  trap 'exit 129' HUP
  trap 'exit 130' INT
  trap 'exit 143' TERM

  # Everything from here to the end reads and writes the shared hooks
  # directory, so it runs under the install lock (see "Concurrent installs").
  ah_hooks_lock

  # Before the branches below, every one of which may return: the notice is
  # about the repository's configuration, not its hooks.
  ah_hooks_notice_old_submodule_recurse

  # Whether core.hooksPath is set outside the repository (see below), asked once:
  # both branches act on the answer.
  local hooks_path_ours=1
  ah_hooks_hooks_path_is_ours || hooks_path_ours=

  ah_hooks_reprobuild_snapshot
  # A dispatcher in the slot means Reprobuild owns the hooks, and installing
  # over it would shadow it -- but only once prek is actually chained behind it
  # for every hook type the configuration installs. With a stage unchained, the
  # dispatcher runs none of that stage's configured hooks
  # (`ah_hooks_manager_is_chained` says why), so the install must proceed: it
  # displaces the dispatcher to `.legacy`, and the handoff below puts it back
  # with the wrapped shim chained as `<hook>.repro-local` -- the layout
  # `repro hooks ensure --vcs` produces. Neither installer clobbers the other.
  #
  # With a core.hooksPath from outside the repository, `$pre_commit_hook` is in
  # that outside directory, and git runs neither this repository's dispatcher
  # nor its hooks. So this branch reports that as the branch below does (the
  # warning, and the failure in CI), and leaves that directory alone: the
  # cleanups below run only in the repository's own hooks directory, never in
  # one other repositories share.
  if ah_hooks_is_dispatcher "$pre_commit_hook" && ah_hooks_manager_is_chained; then
    prek prepare-hooks 9>&- || install_status=$?
    if [ -n "$hooks_path_ours" ]; then
      ah_hooks_remove_stranded_shims "$hooks_dir"
      ah_hooks_remove_stale_wrap_temps "$hooks_dir"
    fi
    ah_hooks_reprobuild_handoff
    if [ -z "$hooks_path_ours" ]; then
      ah_hooks_fail_on_hooks_path_outside
      return "$install_status"
    fi
    ah_hooks_install_nested "$@" 9>&-
    return "$install_status"
  fi

  # A core.hooksPath from outside the repository: install nothing, as `prek
  # install` refuses to, and say so loudly. A developer's dev shell still opens
  # (exit 0); in CI it is a failure, since a CI job that thinks it runs the
  # hooks would not. A nested checkout sees the same setting, so it is not
  # visited either.
  if [ -z "$hooks_path_ours" ]; then
    ah_hooks_reprobuild_handoff
    ah_hooks_fail_on_hooks_path_outside
    return 0
  fi
  if ah_hooks_hooks_path_is_empty; then
    ah_hooks_reprobuild_handoff
    die "core.hooksPath is set to an empty value ($(git config --includes --show-origin --get core.hooksPath 2>/dev/null)), which names no hooks directory; refusing to install, as \`prek install\` does. Unset it, or set it to a directory."
  fi

  ah_hooks_remove_stale_wrap_temps "$hooks_dir"

  # The handoff runs even when the install fails: a half-finished install may
  # already have moved a dispatcher, and the snapshot is the only copy left.
  ah_hooks_install_atomically "$hooks_dir" "$overwrite" "$@" || install_status=$?
  if [ "$install_status" -ne 0 ]; then
    ah_hooks_reprobuild_handoff
    die "the hook install failed (status $install_status)"
  fi

  # Wrap a plain prek shim of a hook type this run did not install: a bare
  # `prek install` left it (it replaces the wrapper, which carries prek's ID,
  # with its own shim).
  local file tmp
  while IFS= read -r file; do
    [ -n "$file" ] || continue
    # The pid tells a later install whether the writer still runs
    # (`ah_hooks_remove_stale_wrap_temps`).
    tmp="$(mktemp "$file.ah-wrap.$$.XXXXXX")"
    if ! render_wrapper "$file" >"$tmp"; then
      rm -f "$tmp"
      die "could not wrap $file"
    fi
    chmod 755 "$tmp"
    # Executable, as in `ah_hooks_place_hook`: an unchanged hook git skips is
    # still replaced.
    if [ -x "$file" ] && cmp -s "$tmp" "$file"; then
      rm -f "$tmp"
    else
      # rename(2), not a rewrite in place: a hook that is running right now
      # (this script runs on dev-shell entry, which a hook itself can cause)
      # keeps reading the file it opened.
      mv -f "$tmp" "$file"
    fi
  done < <(prek_hook_files "$hooks_dir" strict)

  # After wrapping, so that every slot prek wrote is recognisably the wrapper,
  # and over every slot rather than the hook types just installed: a stranded
  # shim behind a pre-push wrapper blocks pushes whichever types this run names.
  ah_hooks_remove_stranded_shims "$hooks_dir"

  # After wrapping, so the shim chained as `<hook>.repro-local` is the wrapper.
  ah_hooks_reprobuild_handoff "$config_types"
  ah_hooks_install_nested "$@" 9>&-
}

main "$@"
