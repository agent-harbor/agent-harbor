#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Install this repository's git hooks as Agent Harbor's FACET, beside the
# shared facet-dispatcher, under facet composition.
#
# Specification: specs/Repository-Git-Hooks.md (RGH-REQ1). The protocol several
# installers share one hooks directory by is Reprobuild's hook specification,
# §"Facet Composition"; this installer applies its layout, its dispatcher, its
# installer steps and shared lock, and its recognisers (K1-K8) and
# transformations (T1-T5) byte for byte, and does not restate them here.
#
# Why a hook enters the dev shell. Every hook in `.pre-commit-config.yaml` is
# `language: system`: its `entry` (`python3 ...`, `cargo ...`, `just ...`) is
# resolved on the PATH of whoever runs git. Inside the Nix dev shell that PATH
# has every tool; outside it (a terminal without direnv, an IDE's git
# integration, a GUI client) it often has none, and prek reports the first
# missing interpreter as a bare `No such file or directory (os error 2)`. So the
# facet, run outside the shell, re-executes itself once through the recorded
# work tree's `scripts/nix-env.sh` before it runs prek.
#
# What this script writes, in `H` (`git rev-parse --git-path hooks`, resolved
# by `cd -P`/`pwd -P`), for each event prek installs (the configuration's
# `default_install_hook_types`, or the `--hook-type` arguments):
#
#   * `H/<event>`, the slot: the vendored facet-dispatcher v1
#     (scripts/hooks/facet-dispatcher-v1.sh, checked against its listed
#     sha256), only into an absent slot, over an older listed revision, or after
#     moving what the slot holds aside: marker-bearing content whose sha is not
#     listed goes to `H/<event>.d/.unlisted-dispatcher`, unknown content to the
#     first free `H/<event>.d/80-local`..`89-local` (`.disabled-8x-local` when
#     its execute bit was clear), Agent Harbor's earlier wrapper (K5) through
#     T2. Another owner's known shape is never adopted: it is reported, named
#     with its owner's installer, and left as it is (see "Held" below);
#   * `H/<event>.d/50-agent-harbor`, its facet, only while the slot holds the
#     current dispatcher revision. Where one checkout runs H: prek's own
#     `PREK=` and `exec "$PREK" hook-impl` lines (taken from `prek install` run
#     into a private scratch directory), preceded by the dev-shell entry and a
#     check that git runs it for the work tree it was installed for. Its
#     header names the configuration it runs (`# facet-config:`) and that work
#     tree (`# facet-worktree:`). Where several checkouts run H (a main
#     checkout with linked worktrees, a linked worktree): Agent Harbor's
#     pinned launcher (scripts/hooks/agent-harbor-prek-v2.sh, written by
#     scripts/hooks/pinned-launcher-lib.sh from the closure row for this
#     host's system), the same bytes for every work tree. Written only when
#     its bytes differ, through `H/<event>.d/.50-agent-harbor.tmp.<pid>`
#     renamed into place, mode 0755;
#   * the superseded stub over its earlier wrapper at `H/<event>.repro-local`
#     (T3), once its facet is written.
#
# What it removes: only its own. Its facet for an event it no longer installs
# (where one checkout runs H: in a shared H each work tree's configuration
# names its own events, so no launcher is removed);
# its migration leftovers (`H/<event>.agent-harbor-v0` once its facet replaced
# the bridge, `.repro-dispatcher.saved` after Reprobuild's T1, the `.ah-wrap.*`
# temporaries and `.ah-install.<pid>.XXXXXX` scratch directories and the
# private locks of earlier installers); its own temporaries; and any config-hook
# registration of its own (config hooks are off: nothing registers).
#
# The pinned launcher (specs/Repository-Git-Hooks.md, "The pinned launcher"),
# for a hooks directory several checkouts run. Before writing it, outside H, in
# Agent Harbor's state folder (${XDG_STATE_HOME:-~/.local/state}/agent-harbor):
#
#   * `hook-launchers/agent-harbor-prek-v2.closures`, the copy of the closure
#     rows it installs from: `# revision <commit>`, the commit at HEAD of this
#     script's own checkout, then `hook-launchers/agent-harbor-prek-v2.closures`
#     as committed there (never the working-tree file, never a checked tree's);
#   * `gcroots/prek-<sha256 of the store path>`, an indirect GC root for the
#     launcher's store path, made by `nix-store --realise <path> --add-root
#     <link>`, which also fetches a closure that is not on the host from a
#     substituter (never a build). Re-asserted on every run, never removed.
#
# Where it cannot be written (a configuration path the template does not list,
# no Nix store, no row for this system, rows not committed; or, failing the
# run, malformed rows, a row whose sha256 is not its launcher's, a closure that
# cannot be fetched or rooted), nothing in H changes: whatever
# `50-agent-harbor` an earlier run left stays, and the report names the
# reason.
#
# Held (specs/Repository-Git-Hooks.md, the ☐ items): the transformations that
# write ANOTHER owner's facet name (T1 for Reprobuild's earlier dispatcher, T2
# for a prek or pre-commit shim) are not applied; such a slot is reported.
#
# Refusals: a `core.hooksPath` set in any scope but the repository's own
# `local` one, a symbolic-link `H`, an `H` outside the git common directory or
# inside the work tree, or one that cannot be resolved, refuse the whole run;
# a symbolic-link slot or `.d`, a `.d` that is not the user's directory or is
# group- or world-writable, and an event the dispatcher does not serve, refuse
# that event only. Each is named, with its remedy; the run exits non-zero. The
# installer never writes or unsets a setting outside the repository's `local`
# configuration.
#
# The shared lock `H/.facets.lock` is held for the whole install and released
# on every exit path; the wait is bounded (AH_GIT_HOOKS_LOCK_TIMEOUT seconds,
# default 60). Every write in H is prepared in a copy of H beside it
# (`<H>.facet-stage.*`), then recorded in `H/.facets.journal` and made one rename at
# a time, so that a run killed in between is finished by the next one
# (scripts/hooks/facet-writer-lib.sh). Another writer's open journal stops the
# run before it writes anything.
#
# Report mode (`--report`, what entering the dev shell runs, nix/devshell.nix)
# writes nothing: it names, for every event, what an install would write,
# migrate, refuse or leave to another owner, and exits non-zero on a refusal or
# on one of the named failures (a marker-only slot, a present
# `.unlisted-dispatcher`, a kept `.agent-harbor-v0` that is not K5, an unlisted
# dispatcher at `<event>.legacy` or `<event>.repro-local`, an older revision or
# a symbolic link at `<event>.repro-local`). Installing is the explicit
# `just reinstall-pre-commit-hooks` or this script.
#
# Nested checkouts: a declared submodule with its own `.pre-commit-config.yaml`
# (`platform`) is its own repository with its own hooks directory; the script
# re-runs itself there (depth one: AH_GIT_HOOKS_NESTED stops the recursion).
#
# Usage: scripts/install-git-hooks.sh [--report] [prek install arguments...]
#   e.g. scripts/install-git-hooks.sh --install-hooks
#        scripts/install-git-hooks.sh --hook-type pre-commit --hook-type pre-push
#        scripts/install-git-hooks.sh --report
# The behaviour is specified by specs/Repository-Git-Hooks.md and tested by
# scripts/test_install_git_hooks.py.

set -euo pipefail

# This script's own absolute path, resolved before anything changes directory:
# `ah_hooks_install_nested` re-runs it from another checkout.
AH_HOOKS_SELF="$(cd "$(dirname "$0")" && pwd)/$(basename "$0")"
readonly AH_HOOKS_SELF
readonly AH_HOOKS_VENDOR_DIR="${AH_HOOKS_SELF%/*}/hooks"
# This script's own checkout: the closure rows come from its HEAD commit.
readonly AH_HOOKS_ROOT="${AH_HOOKS_SELF%/*/*}"

# The pinned launcher's template name, sha256 and configuration paths, its
# substitution, the closure rows' reader and the state folder's paths.
if [ ! -f "$AH_HOOKS_VENDOR_DIR/pinned-launcher-lib.sh" ]; then
  echo "install-git-hooks: $AH_HOOKS_VENDOR_DIR/pinned-launcher-lib.sh is missing; nothing was written." >&2
  exit 1
fi
# shellcheck source=hooks/pinned-launcher-lib.sh
. "$AH_HOOKS_VENDOR_DIR/pinned-launcher-lib.sh"

# The lock and the journal of the hooks directory.
if [ ! -f "$AH_HOOKS_VENDOR_DIR/facet-writer-lib.sh" ]; then
  echo "install-git-hooks: $AH_HOOKS_VENDOR_DIR/facet-writer-lib.sh is missing; nothing was written." >&2
  exit 1
fi
# shellcheck source=hooks/facet-writer-lib.sh
. "$AH_HOOKS_VENDOR_DIR/facet-writer-lib.sh"

# The facet composition's listed texts. The dispatcher is the current revision
# (5); a slot holding it is left as it is. AH_FACET_DISPATCHER_OLDER_SHA256 is
# the space-separated list of earlier published revisions (3 and 4), which an
# installer replaces. Every other marker-bearing slot is unlisted (moved aside).
# Revision 3 (AH_FACET_DISPATCHER_R3_SHA256) refuses the name `<event>.repro-local`.
readonly AH_FACET_DISPATCHER_SHA256=03169c54b3308cef3f9c6189505e795a05f2af1e6f7a073316df3f6c05e6a81a
readonly AH_FACET_DISPATCHER_R3_SHA256=26bb75665553b4654f23cb2a707a0f1df51ef93b422122c1d3ee5051ba92cc62
readonly AH_FACET_DISPATCHER_OLDER_SHA256="$AH_FACET_DISPATCHER_R3_SHA256 ecd7f422af26466bcbb34e69eaa2bedd769602821235f3c05c91ef3122b6d62c"
# The bridge: the current revision (5), hashed with its `# facet-config:` line
# as `-`. Revision 2 (AH_FACET_BRIDGE_R2_SHA256) declares no configuration.
readonly AH_FACET_BRIDGE_SHA256=e52cde5c42c37f6267df0953537595d82a65b13a4d471ebade22cf12707696db
readonly AH_FACET_BRIDGE_R2_SHA256=d809ac93f2babb7e2a9106f28273ec9892664062f7e3321495488c762eddfc14
readonly AH_FACET_SUPERSEDED_SHA256=32ea2f637c1e361e9335163c2ab5a3d7fa6798d161155040dd282bca302781e5

# The events the dispatcher serves (its allowlist, copied from its text).
readonly AH_FACET_EVENTS=" pre-commit prepare-commit-msg commit-msg pre-merge-commit pre-push pre-rebase pre-applypatch applypatch-msg pre-auto-gc push-to-checkout sendemail-validate update pre-receive reference-transaction post-commit post-checkout post-merge post-rewrite post-applypatch post-receive post-update post-index-change "

readonly AH_FACET_NAME=50-agent-harbor
readonly AH_FACET_MARKER="# Agent Harbor's facet v1 (scripts/install-git-hooks.sh)"

# The marker the earlier wrapper (K5) carries.
readonly AH_WRAPPER_MARKER="# Agent Harbor dev-shell hook wrapper v1 (scripts/install-git-hooks.sh)"

# The ID line prek puts in every shim it writes (`is_our_script` in
# crates/prek/src/cli/install.rs; prek 0.3.11 has no earlier IDs).
readonly AH_PREK_SHIM_ID=182c10f181da4464a3eec51b83331688

die() {
  echo "install-git-hooks: $(ah_hooks_real "$*")" >&2
  exit 1
}

say() { echo "install-git-hooks: $(ah_hooks_real "$*")" >&2; }

# While an install is prepared, AH_H is its stage (AH_H_STAGE), a copy of the
# hooks directory AH_H_REAL. A message names the hooks directory.
AH_H_REAL=""
AH_H_STAGE=""
ah_hooks_real() {
  local rest="$1" text=""
  if [ -n "$AH_H_STAGE" ]; then
    while [ "$rest" != "${rest#*"$AH_H_STAGE"}" ]; do
      text="$text${rest%%"$AH_H_STAGE"*}$AH_H_REAL"
      rest="${rest#*"$AH_H_STAGE"}"
    done
  fi
  printf '%s\n' "$text$rest"
}

# A failure: named, and the run's status becomes non-zero.
ah_hooks_status=0
fail() {
  echo "install-git-hooks: FAIL: $(ah_hooks_real "$*")" >&2
  ah_hooks_status=1
}

# A refusal: what was refused and its remedy; the run's status becomes non-zero.
refuse() {
  echo "install-git-hooks: refused: $(ah_hooks_real "$*")" >&2
  ah_hooks_status=1
}

# --- Agent Harbor's earlier shapes and the frameworks' shims ------------------
#
# The recognisers this installer publishes and uses, each EXACT (a near miss is
# unknown content):
#
#   * K5, its earlier wrapper: `ah_hooks_is_wrapper`, a byte-for-byte rendering
#     of one of its templates by `render_wrapper`, kept verbatim below. Every
#     K5 rendering carries prek's header line as its second line. The
#     renderings of a fixed shim are pinned by scripts/fixtures/git-hook-facets;
#   * K8, prek's plain generated shim: `ah_hooks_is_prek_shim`;
#   * K4, python pre-commit's generated shim: `ah_hooks_is_python_pre_commit_shim`.
#
# The code below, up to `ah_hooks_is_python_pre_commit_shim`, is the earlier
# installer's, unchanged: changing a template here would stop it recognising
# what it rendered.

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
# that is what lets an unmodified old wrapper be migrated (T2, T3) while a
# hand-edited one is unknown content. Neither template is rendered any more.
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

ah_hooks_has_wrapper_marker() { grep -q '^# Agent Harbor dev-shell hook wrapper v[0-9]' "$1" 2>/dev/null; }

# Whether file $1 is a wrapper this installer renders, unchanged: a regular file
# (not a symlink) byte for byte equal to what `render_wrapper` makes of it, in
# the current template or an earlier one (`ah_hooks_wrapper_entry`). Rendering
# keeps only the file's own `PREK=` and `exec "$PREK" ... hook-impl` lines, so
# those two are also held to the shape `ah_hooks_is_prek_shim` accepts: an edit
# to either (a command appended to it) does not render itself back into a
# wrapper. Anything else that carries the marker is the user's hook: unknown
# content, adopted as such.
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

# K1, Reprobuild's earlier (v0) dispatcher: a regular file whose line 1 is a
# `#!` line and whose line 2 is exactly `# reprobuild hook dispatcher
# protocol=<digits>`.
ah_hooks_is_k1() {
  [ -f "$1" ] && [ ! -L "$1" ] || return 1
  awk '
    NR == 1 { if ($0 !~ /^#!/) exit 1; next }
    NR == 2 { ok = ($0 ~ /^# reprobuild hook dispatcher protocol=[0-9]+$/); exit !ok }
    END { if (NR < 2) exit 1 }
  ' "$1" 2>/dev/null
}

# Whether line 2 of file $1 carries the dispatcher's marker. A marker alone
# makes nothing a dispatcher; only a listed sha does (`ah_hooks_dispatcher_kind`).
ah_hooks_has_dispatcher_marker() {
  [ -f "$1" ] || return 1
  case "$(sed -n 2p "$1" 2>/dev/null)" in "# facet-dispatcher v1"*) return 0 ;; esac
  return 1
}

# The sha256 of file $1: coreutils' sha256sum, or shasum (macOS).
ah_hooks_sha256() {
  local out
  if command -v sha256sum >/dev/null 2>&1; then
    out="$(sha256sum <"$1")" || return 1
  else
    out="$(shasum -a 256 <"$1")" || return 1
  fi
  printf '%s\n' "${out%% *}"
}

# `current`, `older` or `unlisted` for a regular file $1 carrying the marker,
# by its sha256 against the listed revisions; `none` without the marker.
ah_hooks_dispatcher_kind() {
  local sha
  [ -f "$1" ] && [ ! -L "$1" ] || {
    echo none
    return 0
  }
  sha="$(ah_hooks_sha256 "$1")" || {
    echo none
    return 0
  }
  if [ "$sha" = "$AH_FACET_DISPATCHER_SHA256" ]; then
    echo current
  elif [ -n "$AH_FACET_DISPATCHER_OLDER_SHA256" ] && case " $AH_FACET_DISPATCHER_OLDER_SHA256 " in *" $sha "*) true ;; *) false ;; esac then
    echo older
  elif ah_hooks_has_dispatcher_marker "$1"; then
    echo unlisted
  else
    echo none
  fi
}

# What the slot (or any hook file) $1 holds: absent, symlink, not-file,
# current, older, unlisted, k1, k5, k8, k4, k6 or unknown.
ah_hooks_kind() {
  local file="$1" kind
  if [ -L "$file" ]; then
    echo symlink
    return 0
  fi
  if [ ! -e "$file" ]; then
    echo absent
    return 0
  fi
  if [ ! -f "$file" ]; then
    echo not-file
    return 0
  fi
  kind="$(ah_hooks_dispatcher_kind "$file")"
  if [ "$kind" != none ]; then
    echo "$kind"
    return 0
  fi
  if ah_hooks_is_k1 "$file"; then
    echo k1
  elif ah_hooks_is_wrapper "$file"; then
    echo k5
  elif ah_hooks_is_prek_shim "$file"; then
    echo k8
  elif ah_hooks_is_python_pre_commit_shim "$file"; then
    echo k4
  elif ah_hooks_is_repository_hook "$file"; then
    echo k6
  else
    echo unknown
  fi
}

# --- Paths ---------------------------------------------------------------------

# The real absolute path of directory $1, resolved by the shell itself (never
# through `--path-format`, which a git before 2.31 echoes literally); fails,
# printing nothing, when it cannot be resolved.
ah_hooks_abs() {
  local out
  out="$(cd -P -- "$1" 2>/dev/null && pwd -P)" || return 1
  case "$out" in /*) printf '%s\n' "$out" ;; *) return 1 ;; esac
}

# Whether path $1 lies inside directory $2, compared by whole path components.
ah_hooks_inside() {
  case "$1/" in "$2"/*) return 0 ;; esac
  return 1
}

# Quote $1 for a POSIX shell: single quotes, each `'` in it as `'\''`.
ah_hooks_shell_quote() {
  local quote="'" escaped="'\\''"
  printf "'%s'" "${1//"$quote"/"$escaped"}"
}

ah_hooks_process_exists() {
  # `ps -o pid= -p`, not a bare `ps -p`: macOS's default columns need an
  # entitlement, and `kill -0` fails with EPERM for another user's process.
  kill -0 "$1" 2>/dev/null || ps -o pid= -p "$1" >/dev/null 2>&1
}

# Whether this run is CI's: GITHUB_ACTIONS, not CI (the dev shell exports CI=1).
ah_hooks_in_ci() { [ -n "${GITHUB_ACTIONS:-}" ]; }

# --- core.hooksPath --------------------------------------------------------------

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

# Refuse a core.hooksPath set in any scope but `local` (global, system,
# worktree, command): git then runs another directory's hooks for this
# repository, and writing there would write into hooks other repositories run.
# Each place it is set is named with its scope, origin and value, and with the
# command that removes it; nothing is changed. Read names-only with scopes
# first, as the facet composition says; the values only to name them.
ah_hooks_check_hooks_path() {
  local scope name refused="" origin value
  while IFS=$'\t' read -r scope name; do
    [ -n "$name" ] || continue
    [ "$scope" = local ] || refused=1
  done < <(git config --show-scope --name-only --get-regexp '^core\.hookspath$' 2>/dev/null || true)
  [ -n "$refused" ] || return 0
  # `-z`: an origin naming an unusual path is not C-quoted, a value may hold a tab.
  while IFS= read -r -d '' scope && IFS= read -r -d '' origin && IFS= read -r -d '' value; do
    [ "$scope" != local ] || continue
    refuse "core.hooksPath is set in the $scope git configuration (${origin:-origin unknown}) to '$value', so git runs that directory's hooks for this repository and none of its own. Nothing was written. Remedy: $(ah_hooks_hooks_path_fix "$scope" "$origin"), then run scripts/install-git-hooks.sh again."
  done < <(git config -z --includes --show-scope --show-origin --get-all core.hooksPath 2>/dev/null || true)
  ! ah_hooks_in_ci || say "this is CI (GITHUB_ACTIONS is set): the job fails rather than run without this repository's hooks."
  return 1
}

# The layout of this run, set by `ah_hooks_resolve`: the real hooks directory
# (AH_H; it may not exist yet when AH_H_MISSING is set), the git common
# directory and the work tree.
AH_H=""
AH_H_MISSING=""
AH_COMMON=""
AH_TOP=""

# Resolve H, the git common directory and the work tree, and make the
# whole-run refusals. Returns non-zero, having named the refusal, when the run
# must write nothing.
ah_hooks_resolve() {
  local raw_hooks raw_common raw_top parent
  raw_top="$(git rev-parse --show-toplevel 2>/dev/null)" || raw_top=""
  raw_common="$(git rev-parse --git-common-dir 2>/dev/null)" || raw_common=""
  raw_hooks="$(git rev-parse --git-path hooks 2>/dev/null)" || raw_hooks=""
  AH_TOP="$([ -n "$raw_top" ] && ah_hooks_abs "$raw_top")" || AH_TOP=""
  AH_COMMON="$([ -n "$raw_common" ] && ah_hooks_abs "$raw_common")" || AH_COMMON=""
  if [ -z "$AH_TOP" ] || [ -z "$AH_COMMON" ] || [ -z "$raw_hooks" ]; then
    refuse "the work tree, the git common directory or the hooks directory cannot be resolved to a real path (git answered '${raw_top}', '${raw_common}', '${raw_hooks}'). Run this from a checkout's work tree."
    return 1
  fi
  case "$AH_TOP" in *$'\n'*)
    refuse "the work tree's path holds a newline, which the facet's header cannot record."
    return 1
    ;;
  esac
  ah_hooks_check_hooks_path || return 1
  if [ -L "$raw_hooks" ]; then
    refuse "the hooks directory $raw_hooks is a symbolic link. Replace it with a directory (or remove core.hooksPath) and run this again."
    return 1
  fi
  if [ -d "$raw_hooks" ]; then
    AH_H="$(ah_hooks_abs "$raw_hooks")" || AH_H=""
  elif [ ! -e "$raw_hooks" ]; then
    parent="$(ah_hooks_abs "$(dirname -- "$raw_hooks")")" && AH_H="$parent/$(basename -- "$raw_hooks")" || AH_H=""
    AH_H_MISSING=1
  fi
  if [ -z "$AH_H" ]; then
    refuse "the hooks directory $raw_hooks cannot be resolved to a real path. Check core.hooksPath (git config --show-origin core.hooksPath)."
    return 1
  fi
  if ! ah_hooks_inside "$AH_H" "$AH_COMMON"; then
    if ah_hooks_inside "$AH_H" "$AH_TOP"; then
      refuse "the hooks directory $AH_H lies inside the work tree $AH_TOP, outside its git directory: it is tracked content. Remove the repository's core.hooksPath (git config --local --unset core.hooksPath) and run this again."
    else
      refuse "the hooks directory $AH_H lies outside the git common directory $AH_COMMON. Remove the repository's core.hooksPath (git config --local --unset core.hooksPath) and run this again."
    fi
    return 1
  fi
  return 0
}

# Why the hooks directory is run by more than one checkout, or nothing when it
# is run by this one alone: this checkout is a linked worktree, or the
# repository has linked worktrees.
ah_hooks_shared_reason() {
  local gitdir count
  gitdir="$(ah_hooks_abs "$(git rev-parse --git-dir 2>/dev/null)")" || gitdir=""
  if [ -n "$gitdir" ] && [ "$gitdir" != "$AH_COMMON" ]; then
    printf 'this checkout is a linked worktree, and the hooks directory belongs to the repository all its worktrees share'
    return 0
  fi
  count="$(git worktree list --porcelain 2>/dev/null | grep -c '^worktree ' || true)"
  case "$count" in '' | *[!0-9]*) count=1 ;; esac
  if [ "$count" -gt 1 ]; then
    printf '%s worktrees of this repository (git worktree list) run the hooks directory' "$count"
  fi
}

# --- The pinned launcher ---------------------------------------------------------
#
# specs/Repository-Git-Hooks.md, "The pinned launcher". Set once per run by
# `ah_hooks_launcher_prepare`, for a hooks directory several checkouts run:
#
#   * ah_launcher_state: `ready` (ah_launcher_body holds the launcher to write),
#     `unavailable` (reported, the run's status unchanged) or `failed` (a
#     failure of the run); either of the last two with ah_launcher_reason;
#   * ah_launcher_path: the row's store path; ah_launcher_copy: the copy of
#     the rows this checkout would keep in the state folder (both when ready);
#   * ah_launcher_copy_action: what becomes of the copy in place, which every
#     checkout of the user shares: `write` (missing, unreadable, or this
#     checkout holds every row it holds), `keep` (it holds every row of this
#     checkout: an older branch installs), `diverged` (each holds a row the
#     other lacks; kept, and the run fails with ah_launcher_copy_conflict).
ah_launcher_state=""
ah_launcher_reason=""
ah_launcher_path=""
ah_launcher_body=""
ah_launcher_copy=""
ah_launcher_copy_action=""
ah_launcher_copy_conflict=""

ah_hooks_launcher_unavailable() {
  ah_launcher_state=unavailable
  ah_launcher_reason="$1"
}
ah_hooks_launcher_failed() {
  ah_launcher_state=failed
  ah_launcher_reason="$1"
}

# Whether rows file $2 holds a row that rows file $1 lacks (one row per line).
# An empty $1 lacks every row; an empty $2 holds none. Guarded, because an
# empty `grep -f` pattern file means different things to different greps.
ah_hooks_rows_missing_from() {
  [ -s "$2" ] || return 1
  [ -s "$1" ] || return 0
  grep -Fxv -f "$1" "$2" >/dev/null
}

# The last row for system $2 in rows text $1, as `<version> <path> <sha256>`.
ah_hooks_last_row() {
  local row_system version path sha last=""
  while read -r row_system version path sha; do
    [ "$row_system" != "$2" ] || last="$version $path $sha"
  done <<<"$1"
  printf '%s' "$last"
}

# Decide, writing nothing outside the scratch directory, whether this run can
# write the launcher for configuration $1, and render it. The checks, in
# order: the template lists the configuration; the host has a Nix store; its
# system is one a row can name; this script's checkout has the rows committed
# at HEAD; they read whole; a row names this system; that row's sha256 is the
# launcher's as rendered; and, against the copy in place, that rows are never
# dropped from it (`ah_launcher_copy_action`).
ah_hooks_launcher_prepare() {
  local config="$1" system rev rows version path sha last="" body_sha
  local target existing target_rev
  if ! ah_launcher_listed_config "$config"; then
    ah_hooks_launcher_unavailable "$config is not a configuration path the launcher template $AH_LAUNCHER_TEMPLATE_NAME lists ($AH_LAUNCHER_CONFIG_PATHS)"
    return 0
  fi
  if ! command -v nix-store >/dev/null 2>&1; then
    ah_hooks_launcher_unavailable "this host has no Nix store (no nix-store on PATH), and no other pinned form exists yet"
    return 0
  fi
  if [ ! -d /nix/store ]; then
    ah_hooks_launcher_unavailable "this host has no Nix store (no /nix/store), and no other pinned form exists yet"
    return 0
  fi
  if ! system="$(ah_launcher_system)"; then
    ah_hooks_launcher_unavailable "this host's system ($(uname -s 2>/dev/null) $(uname -m 2>/dev/null)) is none a closure row can name"
    return 0
  fi
  if ! rev="$(git -C "$AH_HOOKS_ROOT" rev-parse --verify -q 'HEAD^{commit}' 2>/dev/null)" || [ -z "$rev" ]; then
    ah_hooks_launcher_unavailable "this installer's checkout $AH_HOOKS_ROOT has no commit, so it has no committed closure rows"
    return 0
  fi
  # As committed: an uncommitted edit of the rows file is not used, so the
  # copy's revision line names exactly what it holds.
  if ! git -C "$AH_HOOKS_ROOT" show "$rev:./hook-launchers/$AH_LAUNCHER_TEMPLATE_NAME.closures" >"$ah_hooks_scratch/rows" 2>/dev/null; then
    ah_hooks_launcher_unavailable "the closure rows are not committed in $rev (hook-launchers/$AH_LAUNCHER_TEMPLATE_NAME.closures in $AH_HOOKS_ROOT)"
    return 0
  fi
  ah_launcher_copy="$ah_hooks_scratch/rows.copy"
  { printf '# revision %s\n' "$rev" && cat "$ah_hooks_scratch/rows"; } >"$ah_launcher_copy" || die "cannot write $ah_launcher_copy"
  if ! rows="$(ah_launcher_read_rows "$ah_launcher_copy" copy)"; then
    ah_hooks_launcher_failed "the closure rows committed in $rev (hook-launchers/$AH_LAUNCHER_TEMPLATE_NAME.closures) were rejected (above)"
    return 0
  fi
  # The last row for this system: rows are append-only, so the newest prek.
  last="$(ah_hooks_last_row "$rows" "$system")"
  if [ -z "$last" ]; then
    ah_hooks_launcher_unavailable "the closure rows list no row for $system (hook-launchers/$AH_LAUNCHER_TEMPLATE_NAME.closures in $rev)"
    return 0
  fi
  read -r version path sha <<<"$last"
  # The copy in place serves every checkout of this user. Rows are
  # append-only, so one that holds every row of this checkout is left (its
  # revision line too), and the launcher is written from ITS last row for
  # this system, so that the hooks directory does not depend on which
  # checkout installed last. One where each side holds a row the other lacks
  # is kept, and fails the run; a launcher is then written only from a row it
  # holds, or a checker would read that launcher as not listed.
  ah_launcher_copy_action=write
  target="$(ah_launcher_rows_copy)"
  printf '%s' "$rows" >"$ah_hooks_scratch/rows.own"
  if existing="$(ah_launcher_read_rows "$target" copy 2>/dev/null)"; then
    printf '%s' "$existing" >"$ah_hooks_scratch/rows.existing"
    if ! ah_hooks_rows_missing_from "$ah_hooks_scratch/rows.existing" "$ah_hooks_scratch/rows.own"; then
      ah_launcher_copy_action=keep
      last="$(ah_hooks_last_row "$existing" "$system")"
      read -r version path sha <<<"$last"
    elif ah_hooks_rows_missing_from "$ah_hooks_scratch/rows.own" "$ah_hooks_scratch/rows.existing"; then
      ah_launcher_copy_action=diverged
      target_rev="$(sed -n '1s/^# revision //p' "$target")"
      ah_launcher_copy_conflict="the copy of the closure rows $target (revision $target_rev) and this checkout's rows (revision $rev) have diverged: each holds a row the other lacks. The copy is kept as it is; merge the two branches' rows (they are append-only) and install again"
      if ! grep -Fxq -- "$system $version $path $sha" "$ah_hooks_scratch/rows.existing"; then
        ah_hooks_launcher_failed "$ah_launcher_copy_conflict. No launcher is written from this checkout's row for $system ($path), which the copy lacks"
        return 0
      fi
    fi
  fi
  ah_launcher_body="$ah_hooks_scratch/launcher"
  if ! ah_launcher_render "$path" "$config" >"$ah_launcher_body"; then
    ah_hooks_launcher_failed "the launcher cannot be written from the template $AH_LAUNCHER_TEMPLATE (above)"
    return 0
  fi
  body_sha="$(ah_launcher_row_sha256 "$ah_launcher_body" "$AH_LAUNCHER_TEMPLATE_NAME")" || die "cannot hash $ah_launcher_body"
  if [ "$body_sha" != "$sha" ]; then
    ah_hooks_launcher_failed "the closure row for $system names $path with sha256 $sha, which is not that of the launcher it names ($body_sha)"
    return 0
  fi
  ah_launcher_path="$path"
  ah_launcher_state=ready
  ah_launcher_reason="prek $version from the closure row for $system"
}

# The garbage-collection root of store path $1.
ah_hooks_launcher_root() {
  local sha
  sha="$(printf '%s' "$1" | ah_launcher_sha256 -)" || return 1
  printf '%s/gcroots/prek-%s\n' "$(ah_launcher_state_dir)" "$sha"
}

# Write file $2 from file $1, mode 0644, through a temporary beside it, only
# when its bytes differ; sets ah_hooks_state_written when it wrote. Called
# directly, never in a subshell, so its temporary is removed on any exit.
ah_hooks_state_written=""
ah_hooks_put_state() {
  local source="$1" target="$2" temp
  ah_hooks_state_written=""
  if [ -f "$target" ] && [ ! -L "$target" ] && cmp -s "$source" "$target"; then
    return 0
  fi
  temp="$target.tmp.$$"
  ah_hooks_temps+=("$temp")
  cp -- "$source" "$temp" && chmod 0644 "$temp" && mv -f -- "$temp" "$target" || {
    rm -f -- "$temp"
    return 1
  }
  ah_hooks_state_written=1
}

# Before any launcher is written: the copy of the rows, then the root of the
# store path, fetching the closure first when it is not on this host. In
# report mode, only says what an install would do. On a failure, the
# launcher's state becomes `failed` and nothing is written into H.
ah_hooks_launcher_apply() {
  local copy root err="$ah_hooks_scratch/nix-store.err" valid=""
  copy="$(ah_launcher_rows_copy)"
  root="$(ah_hooks_launcher_root "$ah_launcher_path")" || die "cannot hash $ah_launcher_path"
  nix-store --check-validity "$ah_launcher_path" >/dev/null 2>&1 && valid=1
  if [ -n "$ah_hooks_report" ]; then
    [ "$ah_launcher_copy_action" != write ] || cmp -s "$ah_launcher_copy" "$copy" 2>/dev/null ||
      say "would write the copy of the closure rows $copy."
    [ -n "$valid" ] || say "would fetch the pinned prek $ah_launcher_path from a substituter: it is not on this host."
    [ "$(readlink "$root" 2>/dev/null)" = "$ah_launcher_path" ] || say "would register the garbage-collection root $root for $ah_launcher_path."
    return 0
  fi
  if ! mkdir -p -- "${copy%/*}" "${root%/*}"; then
    ah_hooks_launcher_failed "cannot create the state folder's directories ${copy%/*} and ${root%/*}"
    return 0
  fi
  if [ "$ah_launcher_copy_action" = write ]; then
    # Another checkout of this user may have installed since this run read
    # the copy (the hooks directory's lock does not cover the state folder):
    # read it again, and never replace a copy that now holds a row this
    # checkout lacks. What is left is the window between this read and the
    # rename.
    if ah_launcher_read_rows "$copy" copy >"$ah_hooks_scratch/rows.now" 2>/dev/null &&
      ah_hooks_rows_missing_from "$ah_hooks_scratch/rows.own" "$ah_hooks_scratch/rows.now"; then
      ah_hooks_launcher_failed "the copy of the closure rows $copy gained a row this checkout lacks while this install ran (another checkout installed); it is kept. Install again"
      return 0
    fi
    ah_hooks_put_state "$ah_launcher_copy" "$copy" || :
    [ -z "$ah_hooks_state_written" ] || say "wrote the copy of the closure rows $copy ($(sed -n 1p "$copy"))."
    if ! cmp -s "$ah_launcher_copy" "$copy"; then
      ah_hooks_launcher_failed "cannot write the copy of the closure rows $copy"
      return 0
    fi
  fi
  [ -n "$valid" ] || say "fetching the pinned prek $ah_launcher_path from a substituter: it is not on this host."
  # Realising an output path substitutes it and never builds; --add-root
  # makes the link and registers it as an indirect root, replacing a link
  # that names something else.
  if ! nix-store --realise "$ah_launcher_path" --add-root "$root" >/dev/null 2>"$err"; then
    ah_hooks_launcher_failed "cannot fetch or root the pinned prek $ah_launcher_path (nix-store --realise --add-root $root): $(tr '\n' ' ' <"$err")"
    return 0
  fi
  # What nix itself says afterwards: the root names the path, and the path is
  # valid in the store. (The launcher still checks its prek at run time, and
  # fails closed when it is gone.)
  if [ "$(readlink "$root" 2>/dev/null)" != "$ah_launcher_path" ] ||
    ! nix-store --check-validity "$ah_launcher_path" >/dev/null 2>&1; then
    ah_hooks_launcher_failed "after nix-store --realise, the root $root does not name $ah_launcher_path, or nix does not hold $ah_launcher_path as valid"
    return 0
  fi
}

# Whether facet $1 is a pinned launcher written from one of Agent Harbor's
# templates, the earlier one included.
ah_hooks_is_own_launcher() {
  [ -f "$1" ] && [ ! -L "$1" ] && ah_launcher_template_of "$1" >/dev/null
}

# --- The shared lock -------------------------------------------------------------

ah_hooks_lock() {
  local timeout="${AH_GIT_HOOKS_LOCK_TIMEOUT:-60}"
  case "$timeout" in '' | *[!0-9]*) die "AH_GIT_HOOKS_LOCK_TIMEOUT must be a whole number of seconds, not '$timeout'" ;; esac
  facet_lock_take "$AH_H" agent-harbor "$timeout" || die "$facet_lock_reason"
  ah_hooks_note
}

ah_hooks_note() {
  [ -z "$facet_lock_note" ] || say "$facet_lock_note"
  facet_lock_note=""
}

# Finish what an interrupted install left, then prepare this one: from here on
# AH_H is the stage.
ah_hooks_stage() {
  facet_resume "$AH_H" agent-harbor || die "$facet_lock_reason"
  ah_hooks_note
  facet_stage "$AH_H" || die "$facet_lock_reason. Nothing was written."
  AH_H_REAL="$AH_H"
  AH_H_STAGE="$facet_stage_dir"
  AH_H="$facet_stage_dir"
}

# The hooks directory becomes the stage, and the lock is given back.
ah_hooks_apply() {
  [ -n "$AH_H_STAGE" ] || return 0
  AH_H="$AH_H_REAL"
  AH_H_STAGE=""
  facet_apply "$AH_H" agent-harbor "cd $(ah_hooks_shell_quote "$AH_TOP") && bash $(ah_hooks_shell_quote "$AH_HOOKS_SELF")" ||
    die "FAIL: the changes named above are not all in place: $facet_lock_reason"
  [ -z "$ah_hooks_sweep" ] || ah_hooks_remove_scratch
  facet_lock_release || die "FAIL: $facet_lock_reason"
}

# --- Cleanup ---------------------------------------------------------------------

ah_hooks_scratch=""
ah_hooks_temps=()

ah_hooks_cleanup() {
  local temp
  for temp in ${ah_hooks_temps[@]+"${ah_hooks_temps[@]}"}; do
    rm -f -- "$temp" 2>/dev/null || true
  done
  [ -z "$ah_hooks_scratch" ] || rm -rf -- "${ah_hooks_scratch:?}"
  ah_hooks_scratch=""
  [ -z "$facet_temp" ] || rm -f -- "$facet_temp"
  if [ -n "$AH_H_STAGE" ]; then
    AH_H_STAGE=""
    say "stopped before anything was written into $AH_H_REAL: no change named above was made there."
  fi
  # A stage whose journal is open stays: the next install finishes from it.
  if [ -n "$facet_stage_dir" ] && [ -f "$facet_stage_dir/.facets.journal" ] &&
    cmp -s "$facet_stage_dir/.facets.journal" "$AH_H/.facets.journal"; then
    say "stopped in the middle: not every change named above is in place, and $AH_H/.facets.journal is open. To finish: $(sed -n '1s/^# facet-journal v1 agent-harbor //p' "$AH_H/.facets.journal")"
  fi
  facet_stage_drop "${AH_H_REAL:-$AH_H}"
  if [ -n "$facet_lock_dir" ]; then
    facet_lock_release || say "$facet_lock_reason"
  fi
}

# Write file $2 from file $1, mode 0755, by renaming a temporary named $3 beside
# it into place, only when its bytes or mode differ. Prints `written` when it
# wrote.
ah_hooks_put() {
  local source="$1" target="$2" temp="$3"
  if [ -f "$target" ] && [ ! -L "$target" ] && cmp -s "$source" "$target" &&
    [ "$(find "$target" -prune -perm 0755 2>/dev/null)" = "$target" ]; then
    return 0
  fi
  ah_hooks_temps+=("$temp")
  cp -- "$source" "$temp" && chmod 0755 "$temp" && mv -f -- "$temp" "$target" || {
    rm -f -- "$temp"
    return 1
  }
  echo written
}

# --- prek's lines ----------------------------------------------------------------

# Run `prek install` with the given arguments into a private scratch git
# directory, so that prek names its executable, its hook-impl invocation and
# the events it installs without touching this repository's hooks. Sets
# ah_hooks_scratch and ah_hooks_events (space-separated).
ah_hooks_prek_events() {
  local status=0 shim
  ah_hooks_scratch="$(mktemp -d "${TMPDIR:-/tmp}/ah-install-git-hooks.XXXXXX")" ||
    die "cannot create a scratch directory in ${TMPDIR:-/tmp}"
  prek install --git-dir "$ah_hooks_scratch" "$@" >"$ah_hooks_scratch/prek.out" 2>&1 || status=$?
  if [ "$status" -ne 0 ]; then
    cat "$ah_hooks_scratch/prek.out" >&2
    die "prek install failed (status $status); nothing was written."
  fi
  ah_hooks_events=""
  for shim in "$ah_hooks_scratch"/hooks/*; do
    [ -f "$shim" ] || continue
    grep -q '^# File generated by prek' "$shim" 2>/dev/null || continue
    ah_hooks_events="$ah_hooks_events${shim##*/} "
  done
}

# Agent Harbor's facet for event $1, from prek's shim for it, recording the work
# tree $2 and the configuration $3.
ah_hooks_render_facet() {
  local event="$1" top="$2" config="$3" shim prek_line exec_line
  shim="$ah_hooks_scratch/hooks/$event"
  prek_line="$(grep -m1 '^[[:space:]]*PREK=' "$shim" | sed 's/^[[:space:]]*//')"
  # shellcheck disable=SC2016 # `$PREK` is matched literally.
  exec_line="$(grep -m1 '^[[:space:]]*exec "\$PREK" .*hook-impl' "$shim" | sed 's/^[[:space:]]*//')"
  [ -n "$prek_line" ] || die "no PREK= line in the $event shim prek wrote; refusing to render an unknown shim"
  [ -n "$exec_line" ] || die "no prek hook-impl line in the $event shim prek wrote; refusing to render an unknown shim"
  printf '#!/bin/sh\n# facet-config: %s\n# facet-worktree: %s\n%s\n' "$config" "$top" "$AH_FACET_MARKER"
  cat <<'EOF'
#
# Agent Harbor's checks for this git event, run by the facet-dispatcher in the
# hook slot (specs/Repository-Git-Hooks.md). Every check is `language: system`,
# so its tools exist only on the dev shell's PATH: outside the shell this
# re-executes itself once through the recorded work tree's scripts/nix-env.sh
# (the nearest one at or above it, for a nested checkout). AH_GIT_HOOK_IN_DEV_SHELL
# marks the re-entered run, and IN_NIX_SHELL (set by `nix develop` and direnv's
# use_flake) a shell that already is the dev shell. Native Windows has no Nix;
# there prek runs directly.
#
# It runs its checks only in the work tree recorded above. Run from a linked
# worktree that shares this hooks directory, it refuses the commit or push and
# asks for an install in the recorded work tree, which writes Agent Harbor's
# pinned launcher; run from a moved, renamed or copied checkout, it refuses
# and asks for a reinstall there.
#
# Do not edit: scripts/install-git-hooks.sh regenerates this file.

# One compound command, parsed whole before any of it runs: a reinstall that
# replaces this file while the hook runs cannot change what it executes.
{
EOF
  printf 'ah_facet_worktree=%s\n' "$(ah_hooks_shell_quote "$top")"
  cat <<'EOF'
HERE="$(cd "$(dirname "$0")" && pwd)"
ah_facet_event="${HERE##*/}"
ah_facet_event="${ah_facet_event%.d}"

ah_facet_top=
if ah_facet_raw="$(git rev-parse --show-toplevel 2>/dev/null)" && [ -n "$ah_facet_raw" ]; then
  ah_facet_top="$(cd -P -- "$ah_facet_raw" 2>/dev/null && pwd -P)" || ah_facet_top=
fi
if [ -z "$ah_facet_top" ]; then
  echo "git hook $ah_facet_event: Agent Harbor's facet $0 was installed for the work tree $ah_facet_worktree, and git runs it in a work tree that cannot be resolved." >&2
  case "$ah_facet_event" in post-*) exit 0 ;; esac
  exit 1
fi
# A linked worktree is one whose git directory is not the common one
# (<common>/worktrees/<name>); a main checkout that was moved, renamed or
# copied has the two equal, and its facet names the old path.
ah_facet_linked=
if [ "$ah_facet_top" != "$ah_facet_worktree" ]; then
  ah_facet_gitdir="$(git rev-parse --git-dir 2>/dev/null)" &&
    ah_facet_gitdir="$(cd -P -- "$ah_facet_gitdir" 2>/dev/null && pwd -P)" || ah_facet_gitdir=
  ah_facet_common="$(git rev-parse --git-common-dir 2>/dev/null)" &&
    ah_facet_common="$(cd -P -- "$ah_facet_common" 2>/dev/null && pwd -P)" || ah_facet_common=
  if [ -n "$ah_facet_gitdir" ] && [ -n "$ah_facet_common" ] && [ "$ah_facet_gitdir" != "$ah_facet_common" ]; then
    ah_facet_linked=1
  fi
  if [ -z "$ah_facet_linked" ]; then
    echo "git hook $ah_facet_event: Agent Harbor's facet $0 was installed for the work tree $ah_facet_worktree, and git runs it in $ah_facet_top, which is not a linked worktree of it: the checkout was moved, renamed or copied." >&2
    echo "Run scripts/install-git-hooks.sh in $ah_facet_top to install the facet for its new path, then run the $ah_facet_event again." >&2
    case "$ah_facet_event" in post-*) exit 0 ;; esac
    exit 1
  fi
fi
if [ -n "$ah_facet_linked" ]; then
  # This facet names one work tree, so it cannot check another worktree that
  # shares the hooks directory; the pinned launcher can (specs/
  # Repository-Git-Hooks.md, "Body, where the hooks directory is run by more
  # than one checkout"). The install that writes it is asked for where this
  # facet came from: the other worktree may hold an older installer, which
  # leaves this file or puts an older hook in its place, or a configuration
  # with fewer events. A nested checkout (the `platform` submodule) has no
  # installer of its own; its superproject's serves it.
  ah_facet_install_root="$ah_facet_worktree"
  while [ "$ah_facet_install_root" != / ] && [ ! -f "$ah_facet_install_root/scripts/install-git-hooks.sh" ]; do
    ah_facet_install_root="$(dirname "$ah_facet_install_root")"
  done
  [ "$ah_facet_install_root" != / ] || ah_facet_install_root="$ah_facet_worktree"
  echo "git hook $ah_facet_event: Agent Harbor's facet $0 was installed for the work tree $ah_facet_worktree only, and git runs it in $ah_facet_top, a worktree that shares the hooks directory: it cannot check that worktree's configuration." >&2
  echo "Run scripts/install-git-hooks.sh in $ah_facet_install_root, with an up-to-date branch checked out there: it installs Agent Harbor's pinned launcher, which checks every worktree, or says what is missing." >&2
  case "$ah_facet_event" in post-*) exit 0 ;; esac
  echo "Then run the $ah_facet_event again." >&2
  exit 1
fi

ah_hook_in_env=
case "$(uname -s 2>/dev/null || echo unknown)" in
MINGW* | MSYS* | CYGWIN* | Windows_NT) ah_hook_in_env=1 ;;
esac
if [ -n "${IN_NIX_SHELL:-}" ] || [ -n "${AH_GIT_HOOK_IN_DEV_SHELL:-}" ]; then
  ah_hook_in_env=1
fi

if [ -z "$ah_hook_in_env" ]; then
  # The nearest scripts/nix-env.sh at or above the work tree: a nested checkout
  # (the `platform` submodule) enters its superproject's shell.
  ah_hook_shell_root="$ah_facet_worktree"
  while [ "$ah_hook_shell_root" != / ] && [ ! -x "$ah_hook_shell_root/scripts/nix-env.sh" ]; do
    ah_hook_shell_root="$(dirname "$ah_hook_shell_root")"
  done
  ah_hook_entry="$ah_hook_shell_root/scripts/nix-env.sh"
  if [ ! -x "$ah_hook_entry" ]; then
    echo "git hook $ah_facet_event: not running in the Agent Harbor dev shell, and cannot enter it: no executable scripts/nix-env.sh at or above $ah_facet_worktree." >&2
    echo "Run the commit or push from inside the dev shell (\`nix develop\`, direnv)." >&2
    exit 1
  fi
  # The re-entered run deletes this file first, which tells a failure to enter
  # the shell from a check that ran and failed.
  ah_hook_started="$(mktemp "${TMPDIR:-/tmp}/ah-git-hook.XXXXXX")" || {
    echo "git hook $ah_facet_event: cannot create a temporary file to enter the Agent Harbor dev shell." >&2
    exit 1
  }
  trap 'rm -f "$ah_hook_started"' EXIT
  trap 'exit 129' HUP
  trap 'exit 130' INT
  trap 'exit 143' TERM
  AH_GIT_HOOK_IN_DEV_SHELL=1
  AH_GIT_HOOK_STARTED_FILE="$ah_hook_started"
  AH_GIT_HOOK_WORKTREE="$ah_facet_worktree"
  export AH_GIT_HOOK_IN_DEV_SHELL AH_GIT_HOOK_STARTED_FILE AH_GIT_HOOK_WORKTREE
  # nix-env.sh runs `nix develop .` from the shell root, then the facet again
  # from its own work tree (which selects the configuration prek reads). stdin
  # (pre-push's ref lines) is inherited. The single quotes are deliberate.
  # shellcheck disable=SC2016
  (cd "$ah_hook_shell_root" && "$ah_hook_entry" -c 'cd "$AH_GIT_HOOK_WORKTREE" && exec "$0" "$@"' "$HERE/$(basename "$0")" "$@")
  ah_hook_status=$?
  if [ -e "$ah_hook_started" ]; then
    rm -f "$ah_hook_started"
    echo "git hook $ah_facet_event: could not enter the Agent Harbor dev shell (scripts/nix-env.sh exited with status $ah_hook_status before the hook started)." >&2
    echo "The checks need the dev shell's tools. Check that \`nix develop\` works in $ah_hook_shell_root, or commit/push from inside the dev shell." >&2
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
        echo "git hook $ah_facet_event: prek is not on PATH in this environment; enter the Agent Harbor dev shell." >&2
        exit 1
    fi
fi

EOF
  printf '%s\n}\n' "$exec_line"
}

# Whether facet $1 is Agent Harbor's real facet (its marker line).
ah_hooks_is_own_facet() {
  [ -f "$1" ] && [ ! -L "$1" ] && [ "$(sed -n 4p "$1" 2>/dev/null)" = "$AH_FACET_MARKER" ]
}

# Whether hook file $1 runs a framework's `hook-impl` with configuration $2: a
# line that `exec`s a command with that argument, or pre-commit's `ARGS=(` line.
# The configuration is the one that line's `--config` (`-c`) names, else the
# framework's default. A name this cannot tell to be $2 is no match: checks that
# run twice are better than checks that do not run.
ah_hooks_runs_config() {
  local named
  [ -f "$1" ] && [ ! -L "$1" ] || return 1
  named="$(awk '
    part == "" && /^[ \t]*#/ { next }
    { line = part $0; part = "" }
    line ~ /\\$/ { sub(/\\$/, " ", line); part = line; next }
    line ~ /^[ \t]*exec[ \t].*[ \t]hook-impl([ \t]|$)/ || line ~ /^[ \t]*ARGS=\(hook-impl([ \t)]|$)/ {
      found = 1
      n = split(line, word, /[ \t]+/)
      for (i = 1; i <= n && word[i] != "--"; i++) {
        gsub(/["\047()]/, "", word[i])
        # Another directory (`prek install` in a subproject writes `--cd`), or
        # `-c` with its value attached.
        if (word[i] ~ /^(-C|--cd(=|$)|-c.)/) { name = "?"; break }
        if (word[i - 1] == "--config" || word[i - 1] == "-c") name = word[i]
        else if (word[i] ~ /^--config=/) name = substr(word[i], 10)
      }
      print name
      exit
    }
    END { exit !found }
  ' "$1" 2>/dev/null)" || return 1
  case "$named" in
  '') case "$2" in .pre-commit-config.yaml | .pre-commit-config.yml) return 0 ;; esac ;;
  "$2" | "./$2" | "$AH_TOP/$2") return 0 ;;
  esac
  return 1
}

# Whether file $1 is the installing user's. In the stage every copy is, so the
# file it was copied from is judged.
ah_hooks_is_mine() {
  local file="$1"
  if [ -n "$AH_H_STAGE" ] && [ -e "$AH_H_REAL${file#"$AH_H_STAGE"}" ]; then file="$AH_H_REAL${file#"$AH_H_STAGE"}"; fi
  [ -n "$(find "$file" -prune -user "$(id -u)" 2>/dev/null)" ]
}

# Whether others can write to file $1: the dispatcher refuses such a facet.
ah_hooks_is_writable_by_others() {
  [ -n "$(find "$1" -prune -perm -0002 2>/dev/null)$(find "$1" -prune -perm -0020 2>/dev/null)" ]
}

# Reprobuild's repository installer's hook (recogniser K6).
ah_hooks_is_repository_hook() {
  [ -f "$1" ] && [ ! -L "$1" ] &&
    [ "$(sed -n 2p "$1" 2>/dev/null)" = "# git-hooks: generated by scripts/install-git-hooks.sh" ]
}

# Whether file $1 is Reprobuild's default framework facet, `50-prek`, and no
# bridge. It yields to a repository's own facet: this installer writes its facet
# beside it, and the next `repro hooks ensure` removes it. The name decides, not
# the bytes: which launchers are Reprobuild's is known to its own build only.
ah_hooks_prek_facet_yields() {
  [ "${1##*/}" = 50-prek ] && [ -f "$1" ] &&
    case "$(sed -n 2p "$1" 2>/dev/null)" in "# facet-bridge v1"*) false ;; *) true ;; esac
}

# What else runs configuration $2 for the event whose `.d` is $1, as a path below
# the hooks directory, or nothing. One of:
#   * another owner's `50-*` facet that declares it (the first `# facet-config:`
#     on lines 2 to 4), or a revision 2 bridge kept for a prek or pre-commit shim
#     (which runs the default configuration and declares nothing). Reprobuild's
#     `50-prek` counts only as a bridge: see ah_hooks_prek_facet_yields;
#   * another owner's framework hook at `<event>.repro-local` (K4, K6, K8), run by
#     Reprobuild's earlier dispatcher from behind its bridge;
#   * an adopted `8x-local` that runs a framework's `hook-impl` with it.
ah_hooks_other_config_owner() {
  local d="$1" config="$2" event="${1##*/}" chained facet name owner LC_ALL=C
  event="${event%.d}"
  for facet in "$d"/50-*; do
    [ -f "$facet" ] || continue
    name="${facet##*/}"
    [ "$name" != "$AH_FACET_NAME" ] || continue
    # The dispatcher's own rule: it skips any other name (50-prek.orig).
    owner="${name#50-}"
    case "$owner" in '' | [!a-z]* | *[!a-z0-9-]* | *-) continue ;; esac
    ! ah_hooks_prek_facet_yields "$facet" || continue
    if [ "$(sed -n '2,4{/^# facet-config: /{p;q;};}' "$facet" 2>/dev/null)" = "# facet-config: $config" ]; then
      printf '%s\n' "$event.d/$name"
      return 0
    fi
    case "$owner" in prek | pre-commit) ;; *) continue ;; esac
    case "$config" in .pre-commit-config.yaml | .pre-commit-config.yml) ;; *) continue ;; esac
    if [ "$(ah_hooks_sha256 "$facet" 2>/dev/null)" = "$AH_FACET_BRIDGE_R2_SHA256" ]; then
      printf '%s\n' "$event.d/$name"
      return 0
    fi
  done
  chained="${d%.d}.repro-local"
  if ah_hooks_is_k1 "${d%.d}.reprobuild-v0" &&
    case "$(sed -n 2p "$d/90-reprobuild" 2>/dev/null)" in "# facet-bridge v1"*) true ;; *) false ;; esac &&
    ah_hooks_runs_config "$chained" "$config" &&
    { ah_hooks_is_prek_shim "$chained" || ah_hooks_is_python_pre_commit_shim "$chained" || ah_hooks_is_repository_hook "$chained"; }; then
    printf '%s\n' "$event.repro-local"
    return 0
  fi
  for facet in "$d"/8[0-9]-local; do
    ah_hooks_runs_config "$facet" "$config" || continue
    printf '%s\n' "$event.d/${facet##*/}"
    return 0
  done
  return 1
}

# The first free `80-local`..`89-local` in `.d` $1 for a file whose execute
# bit is set ($2 = x) or clear: `NN-local` or `.disabled-NN-local`. Fails when
# all ten are taken.
ah_hooks_free_local() {
  local d="$1" n
  for n in 80 81 82 83 84 85 86 87 88 89; do
    if [ ! -e "$d/$n-local" ] && [ ! -L "$d/$n-local" ] && [ ! -e "$d/.disabled-$n-local" ] && [ ! -L "$d/.disabled-$n-local" ]; then
      if [ "$2" = x ]; then printf '%s\n' "$n-local"; else printf '%s\n' ".disabled-$n-local"; fi
      return 0
    fi
  done
  return 1
}

# A free `.unlisted-dispatcher` name in `.d` $1.
ah_hooks_free_unlisted() {
  local d="$1" n=1
  if [ ! -e "$d/.unlisted-dispatcher" ] && [ ! -L "$d/.unlisted-dispatcher" ]; then
    printf '.unlisted-dispatcher\n'
    return 0
  fi
  while [ -e "$d/.unlisted-dispatcher.$n" ] || [ -L "$d/.unlisted-dispatcher.$n" ]; do n=$((n + 1)); done
  printf '.unlisted-dispatcher.%s\n' "$n"
}

# The K1 at `<event>.legacy` or `<event>.legacy.<n>` beside slot $1, if any.
ah_hooks_k1_aside() {
  local file rest
  for file in "$1.legacy" "$1".legacy.*; do
    [ -f "$file" ] || continue
    rest="${file#"$1.legacy"}"
    case "$rest" in '') ;; .*[!0-9]* | .) continue ;; .*) ;; *) continue ;; esac
    ah_hooks_is_k1 "$file" && {
      printf '%s\n' "${file##*/}"
      return 0
    }
  done
  return 1
}

# Per-event refusals for `.d` $1 (that does exist). Prints the reason.
ah_hooks_d_refusal() {
  local d="$1" uid
  # The stage's copy is always this user's: the real directory is judged.
  [ -z "$AH_H_STAGE" ] || d="$AH_H_REAL${d#"$AH_H_STAGE"}"
  if [ -L "$d" ]; then
    echo "$d is a symbolic link"
    return 0
  fi
  [ -e "$d" ] || return 1
  if [ ! -d "$d" ]; then
    echo "$d is not a directory"
    return 0
  fi
  uid="$(id -u)"
  [ -n "$(find "$d" -prune -user "$uid" 2>/dev/null)" ] || {
    echo "$d is not owned by the user running the install"
    return 0
  }
  if [ -n "$(find "$d" -prune -perm -0002 2>/dev/null)$(find "$d" -prune -perm -0020 2>/dev/null)" ]; then
    echo "$d is group- or world-writable"
    return 0
  fi
  return 1
}

# Create `.d` $1, mode 0755, if missing.
ah_hooks_ensure_d() {
  [ -d "$1" ] || mkdir -m 0755 -- "$1" || return 1
}

# Write the canonical dispatcher into slot $1.
ah_hooks_write_dispatcher() {
  local slot="$1"
  ah_hooks_put "$AH_HOOKS_VENDOR_DIR/facet-dispatcher-v1.sh" "$slot" "$AH_H/.${slot##*/}.facet-dispatcher.tmp.$$" >/dev/null
}

# What a dispatcher that refuses to run means for event $1.
ah_hooks_refusal_effect() {
  case "$1" in post-*) echo "no facet runs for $1" ;; *) echo "every $1 is refused" ;; esac
}

ah_hooks_fail_chained_link() {
  fail "$1: $1.repro-local, which Reprobuild's earlier dispatcher (K1) runs, is a symbolic link to a facet-dispatcher, and that refuses to run through a link: $(ah_hooks_refusal_effect "$1"). Replace the link with the file it names, then run this again."
}

ah_hooks_fail_chained_unlisted() {
  fail "$1: $1.repro-local, which Reprobuild's earlier dispatcher (K1) runs, holds a dispatcher whose sha256 is not listed; it is left in place. Look at it, then replace it with scripts/hooks/facet-dispatcher-v1.sh (mode 0755)."
}

# Event $1's moved dispatcher is an older revision: replace it with the current
# one, or, in report mode, name it. Revision 3 refuses to run under the name
# `<event>.repro-local`, which is a failure; a later one runs.
ah_hooks_repair_chained() {
  local event="$1" effect
  if [ "$(ah_hooks_sha256 "$AH_H/$event.repro-local")" != "$AH_FACET_DISPATCHER_R3_SHA256" ]; then
    if [ -n "$ah_hooks_report" ]; then
      say "$event: would replace the older facet-dispatcher revision at $event.repro-local."
    elif ah_hooks_write_dispatcher "$AH_H/$event.repro-local"; then
      say "$event: replaced the older facet-dispatcher revision at $event.repro-local."
    else
      fail "$event: cannot replace the older facet-dispatcher at $event.repro-local; the older one still runs there."
      return 1
    fi
    return 0
  fi
  effect="$(ah_hooks_refusal_effect "$event")"
  if [ -n "$ah_hooks_report" ]; then
    fail "$event: Reprobuild's installer moved the facet-dispatcher to $event.repro-local, and that older revision refuses to run under this name: $effect. Run scripts/install-git-hooks.sh, which replaces it with the current revision."
  elif ah_hooks_write_dispatcher "$AH_H/$event.repro-local"; then
    say "$event: replaced the older facet-dispatcher at $event.repro-local, where Reprobuild's installer had moved it and it refused to run."
  else
    fail "$event: cannot replace the older facet-dispatcher at $event.repro-local: $effect."
    return 1
  fi
}

# --- One event -------------------------------------------------------------------

# Install (or, in report mode, describe) event $1. Uses AH_H, the mode, the
# shared reason ($2: empty when one checkout runs H), the configuration ($3).
# Where several checkouts run H, its facet is the pinned launcher, and nothing
# is changed for the event unless the launcher is ready (ah_launcher_state).
# A step that cannot be prepared ends the run: the stage may hold half of a
# migration by then (the slot moved away, no dispatcher in it), and it is
# dropped, so the hooks directory stays as it was.
ah_hooks_event() {
  local event="$1" shared="$2" config="$3" slot d facet kind why aside legacy_kind other name report
  local holder where chained="" written ours="" announced="" claimed=""
  slot="$AH_H/$event"
  d="$AH_H/$event.d"
  facet="$d/$AH_FACET_NAME"
  report="$ah_hooks_report"
  case "$AH_FACET_EVENTS" in *" $event "*) ;; *)
    refuse "$event: the facet-dispatcher does not serve this event, so no facet is installed for it."
    return 0
    ;;
  esac
  if [ -L "$slot" ]; then
    refuse "$event: the hook $slot is a symbolic link; it is left as it is (moved into $event.d, the dispatcher would refuse it and block every $event). Replace the link with the file it names, then run this again."
    return 0
  fi
  if why="$(ah_hooks_d_refusal "$d")"; then
    refuse "$event: $why; nothing is written for $event. Make it a directory of yours with mode 0755, then run this again."
    return 0
  fi
  kind="$(ah_hooks_kind "$slot")"
  # The file that holds the facet-dispatcher, or will: the slot, or
  # `<event>.repro-local` where Reprobuild's installer moved it behind its own
  # dispatcher (K1), which runs it from there. It is judged and repaired there
  # as in the slot, and its facets are written the same.
  holder="$slot"
  where="the slot"
  if [ "$kind" = k1 ]; then
    if [ -L "$slot.repro-local" ] && ah_hooks_has_dispatcher_marker "$slot.repro-local"; then
      ah_hooks_fail_chained_link "$event"
      return 0
    fi
    case "$(ah_hooks_kind "$slot.repro-local")" in
    current | older | unlisted)
      chained=1
      holder="$slot.repro-local"
      where="$event.repro-local, behind Reprobuild's earlier dispatcher (K1)"
      kind="$(ah_hooks_kind "$holder")"
      ;;
    esac
  fi

  # The kept body of an earlier bridge is re-checked on every run.
  if [ -e "$AH_H/$event.agent-harbor-v0" ] && ! ah_hooks_is_wrapper "$AH_H/$event.agent-harbor-v0"; then
    fail "$event: $AH_H/$event.agent-harbor-v0 does not match K5 (Agent Harbor's earlier wrapper, byte for byte), so the bridge in $event.d runs content this installer did not write. It is left in place; restore the wrapper or remove both it and $event.d/$AH_FACET_NAME, then run this again."
    return 0
  fi

  if [ -n "$shared" ] && [ "$ah_launcher_state" != ready ]; then
    # The one change made here: a moved dispatcher that refuses its name.
    if [ -n "$chained" ]; then
      case "$kind" in
      older) ah_hooks_repair_chained "$event" || return 0 ;;
      unlisted)
        ah_hooks_fail_chained_unlisted "$event"
        return 0
        ;;
      esac
    fi
    say "$event: left as it is: the hooks directory is shared by several checkouts ($shared). A facet for one work tree is not written into a hooks directory several checkouts run (specs/Repository-Git-Hooks.md); $where holds $(ah_hooks_kind_words "$(ah_hooks_kind "$holder")")$([ -e "$facet" ] && printf ', and %s is kept' "$event.d/$AH_FACET_NAME")."
    return 0
  fi

  case "$kind" in
  not-file)
    refuse "$event: $slot is not a regular file; it is left as it is."
    return 0
    ;;
  k1)
    say "$event: left as it is: Reprobuild's earlier dispatcher (K1) holds the slot. Converting it (T1) writes Reprobuild's facet name, which waits on a decision; Reprobuild's installer converts it. No $AH_FACET_NAME is written while the slot runs no facets."
    if ah_hooks_is_wrapper "$AH_H/$event.repro-local"; then
      say "$event: Agent Harbor's checks run once, from its earlier wrapper at $event.repro-local."
    elif ah_hooks_is_prek_shim "$AH_H/$event.repro-local"; then
      say "$event: Agent Harbor's checks run from prek's generated shim at $event.repro-local."
    else
      say "$event: Agent Harbor's checks do not run for $event: nothing of Agent Harbor's is chained at $event.repro-local behind Reprobuild's dispatcher. Reprobuild's installer converts this layout."
    fi
    return 0
    ;;
  k4 | k8)
    if [ "$kind" = k8 ]; then name="prek's generated shim"; else name="python pre-commit's generated shim"; fi
    legacy_kind="$(ah_hooks_kind "$slot.legacy")"
    case "$legacy_kind" in
    current | older)
      say "$event: left as it is: $name holds the slot and the facet-dispatcher sits at $event.legacy (a bare install of that framework). Its shim runs $event.legacy first, so every facet, $AH_FACET_NAME among them, runs, and then it runs the configuration again: Agent Harbor's checks run twice. Converting the shim writes its owner's facet name, which waits on a decision; to end the double run now, move $event.legacy back over $event."
      ;;
    unlisted)
      fail "$event: $event.legacy holds a dispatcher whose sha256 is not listed (a facet-dispatcher marker, unknown bytes), and $name runs it. It is left in place; replace it with the canonical text (scripts/install-git-hooks.sh, once $event.legacy is removed) or remove it."
      ;;
    *)
      say "$event: left as it is: $name holds the slot. Converting it (T2) writes $([ "$kind" = k8 ] && echo "prek's" || echo "pre-commit's") facet name, which waits on a decision; that framework's checks run as before."
      ;;
    esac
    return 0
    ;;
  k6)
    say "$event: left as it is: the hook of Reprobuild's repository installer holds the slot. That installer converts it; no $AH_FACET_NAME is written while the slot runs no facets."
    return 0
    ;;
  k5)
    if aside="$(ah_hooks_k1_aside "$slot")"; then
      say "$event: left as it is: Agent Harbor's earlier wrapper holds the slot and Reprobuild's earlier dispatcher sits at $aside, behind the wrapper. Bridging the wrapper there would leave nothing that runs $aside once the bridge goes; Reprobuild's installer converts it first."
      return 0
    fi
    # The facet-dispatcher at `.legacy`, moved there when an older installer wrote
    # the wrapper over it: the slot gets it back below, and this copy goes (T2, T2b).
    legacy_kind="$(ah_hooks_kind "$slot.legacy")"
    case "$legacy_kind" in
    current | older) ;;
    unlisted)
      # ah_hooks_global_failures names it as a failure.
      say "$event: left as it is: Agent Harbor's earlier wrapper holds the slot, with an unlisted dispatcher at $event.legacy."
      return 0
      ;;
    absent) legacy_kind="" ;;
    *)
      say "$event: left as it is: Agent Harbor's earlier wrapper holds the slot and runs $event.legacy ($(ah_hooks_kind_words "$legacy_kind")) before its checks; a facet would not run it. Move $event.legacy into $event.d as 80-local yourself if it should keep running, then run this again."
      return 0
      ;;
    esac
    if [ -e "$AH_H/$event.agent-harbor-v0" ] || [ -L "$AH_H/$event.agent-harbor-v0" ]; then
      fail "$event: Agent Harbor's earlier wrapper holds the slot and $event.agent-harbor-v0 exists already; it is left as it is."
      return 0
    fi
    # The slot runs no facet while the wrapper holds it, so that facet's owner
    # has not finished; converting it here would leave the kept wrapper behind
    # the bridge for good, beside a facet that runs the same configuration.
    # With the dispatcher at `.legacy` that facet does run, and the wrapper runs the
    # configuration a second time: the wrapper goes (T2b).
    other="$(ah_hooks_other_config_owner "$d" "$config")" || other=""
    # An adopted hook has no owner to finish anything: the wrapper becomes this
    # installer's facet, and the double run is named below.
    [ -n "$legacy_kind" ] || case "$other" in */8?-local) other="" ;; esac
    if [ -n "$other" ]; then
      if [ -z "$legacy_kind" ]; then
        say "$event: left as it is: Agent Harbor's earlier wrapper holds the slot, and $other, which runs $config, does not run while the wrapper is there. Finish the install that wrote $other, then move $slot out of the hooks directory and run this again."
        return 0
      fi
      if [ -n "$report" ]; then
        say "$event: $config runs twice: from $other and from Agent Harbor's earlier wrapper in the slot. An install removes the wrapper and moves the facet-dispatcher back from $event.legacy (T2b)."
      else
        ah_hooks_write_dispatcher "$slot" || die "FAIL: $event: cannot move the facet-dispatcher back into the slot (T2b)"
        say "$event: removed Agent Harbor's earlier wrapper from the slot and wrote the facet-dispatcher there again (T2b): $other runs $config."
      fi
    elif [ -n "$report" ]; then
      say "$event: would migrate Agent Harbor's earlier wrapper in the slot (T2) and write the facet-dispatcher and $AH_FACET_NAME."
      ours=1
      announced=1
    else
      ah_hooks_ensure_d "$d" || die "FAIL: $event: cannot create $d"
      # T2: bridge first (not run while the slot is the wrapper), then the
      # wrapper to its kept name, then the dispatcher: each a whole-file rename.
      # All of it happens in the stage, where this run's facet replaces the
      # bridge before anything reaches the hooks directory.
      sed '4s|^# facet-config: -$|# facet-config: .pre-commit-config.yaml|' "$AH_HOOKS_VENDOR_DIR/facet-bridge-v1.sh" >"$ah_hooks_scratch/$event.bridge" &&
        ah_hooks_put "$ah_hooks_scratch/$event.bridge" "$facet" "$d/.$AH_FACET_NAME.tmp.$$" >/dev/null &&
        mv -- "$slot" "$AH_H/$event.agent-harbor-v0" &&
        ah_hooks_write_dispatcher "$slot" || die "FAIL: $event: the migration of the earlier wrapper (T2) failed"
      say "$event: migrated Agent Harbor's earlier wrapper (T2) and wrote the facet-dispatcher."
      ours=1
    fi
    ;;
  absent | current | older)
    if [ -n "$report" ]; then
      if [ -n "$chained" ] && [ "$kind" = older ]; then
        ah_hooks_repair_chained "$event"
      elif [ "$kind" != current ]; then
        say "$event: would write the facet-dispatcher into the slot ($([ "$kind" = absent ] && echo "it is empty" || echo "it holds an older revision"))."
      elif [ ! -x "$holder" ]; then
        say "$event: the facet-dispatcher in $where is not executable, so no facet runs for $event; an install makes it executable (mode 0755)."
      fi
    else
      ah_hooks_ensure_d "$d" || die "FAIL: $event: cannot create $d"
      # A current dispatcher (its sha256 checked by ah_hooks_kind) whose
      # execute bit is clear is skipped by git, and with it every facet.
      if [ "$kind" = current ] && [ ! -x "$holder" ]; then
        chmod -- 0755 "$holder" || die "FAIL: $event: cannot make the facet-dispatcher in $holder executable"
        say "$event: the facet-dispatcher in $where was not executable, so no facet ran; made it executable (mode 0755)."
      fi
      if [ -n "$chained" ] && [ "$kind" = older ]; then
        ah_hooks_repair_chained "$event" || return 0
      elif [ "$kind" != current ]; then
        ah_hooks_write_dispatcher "$slot" || die "FAIL: $event: cannot write the facet-dispatcher into $slot"
        say "$event: wrote the facet-dispatcher."
      fi
    fi
    ;;
  unlisted)
    if [ -n "$report" ]; then
      fail "$event: $where carries the facet-dispatcher's marker but its sha256 is not listed; an install moves it to $event.d/.unlisted-dispatcher and writes the canonical text."
      return 0
    fi
    ah_hooks_ensure_d "$d" || die "FAIL: $event: cannot create $d"
    aside="$(ah_hooks_free_unlisted "$d")"
    mv -- "$holder" "$d/$aside" && ah_hooks_write_dispatcher "$holder" || die "FAIL: $event: cannot replace the unlisted dispatcher"
    say "$event: WARNING: $where carried the facet-dispatcher's marker but no listed sha256; moved it, unchanged, to $event.d/$aside (never run) and wrote the canonical dispatcher. Look at it, then delete it."
    ;;
  unknown)
    if ! ah_hooks_is_mine "$slot"; then
      refuse "$event: the hook in the slot is not one this installer knows, and it is not owned by the user running the install; the dispatcher would refuse it and block every $event. Nothing is written for $event."
      return 0
    fi
    if [ -n "$report" ]; then
      say "$event: would adopt the hook in the slot (unknown content) into $event.d as 8x-local, unchanged, and write the facet-dispatcher."
      ! ah_hooks_is_writable_by_others "$slot" || say "$event: would clear the group and world write bits of the hook in the slot, which the dispatcher refuses."
      if [ -x "$slot" ] && ah_hooks_runs_config "$slot" "$config"; then claimed="the hook in the slot"; fi
    else
      ah_hooks_ensure_d "$d" || die "FAIL: $event: cannot create $d"
      if [ -x "$slot" ]; then why=x; else why=-; fi
      if ! name="$(ah_hooks_free_local "$d" "$why")"; then
        refuse "$event: the hook in the slot is not one this installer knows, and $event.d has no free 80-local..89-local to adopt it into ($(cd "$d" && ls -d 8?-local .disabled-8?-local 2>/dev/null | tr '\n' ' ')). Nothing is written for $event."
        return 0
      fi
      mv -- "$slot" "$d/$name" && ah_hooks_write_dispatcher "$slot" || die "FAIL: $event: cannot adopt the hook in the slot"
      say "$event: adopted the hook that was in the slot, unchanged, as $event.d/$name, and wrote the facet-dispatcher."
    fi
    ;;
  esac

  # The slot, or $holder behind K1, now holds (or, reported, would hold) the
  # current dispatcher. A second copy at `.legacy` is only in the way: a framework
  # run from a facet would run it again, and the dispatcher refuses that.
  if [ -z "$chained" ]; then
    for name in "$slot.legacy" "$slot".legacy.*; do
      case "${name#"$slot.legacy"}" in '') ;; .*[!0-9]* | .) continue ;; esac
      case "$(ah_hooks_dispatcher_kind "$name")" in current | older) ;; *) continue ;; esac
      if [ -n "$report" ]; then
        say "$event: would remove ${name##*/}, a second copy of the facet-dispatcher."
      else
        rm -f -- "$name" || die "FAIL: $event: cannot remove $name"
        say "$event: removed ${name##*/}, a second copy of the facet-dispatcher."
      fi
    done
  fi
  for name in "$d"/8[0-9]-local; do
    [ -f "$name" ] && [ ! -L "$name" ] || continue
    if ! ah_hooks_is_mine "$name"; then
      fail "$event: $event.d/${name##*/} is not owned by the user running the install, and the dispatcher refuses it; it is left in place."
    elif ah_hooks_is_writable_by_others "$name"; then
      if [ -n "$report" ]; then
        say "$event: would clear the group and world write bits of $event.d/${name##*/}, which the dispatcher refuses."
      else
        chmod -- go-w "$name" || die "FAIL: $event: cannot clear the write bits of $name"
        say "$event: $event.d/${name##*/} was group- or world-writable, which the dispatcher refuses; cleared those write bits."
      fi
    fi
    ! ah_hooks_is_k1 "$name" ||
      say "$event: $event.d/${name##*/} holds Reprobuild's earlier dispatcher (K1, left by an earlier adoption); left for Reprobuild's installer (T1)."
  done
  ! ah_hooks_is_own_facet "$facet" && ! ah_hooks_is_own_launcher "$facet" || ours=1
  if other="${claimed:-$(ah_hooks_other_config_owner "$d" "$config")}" && [ -n "$other" ]; then
    why=""
    case "$other" in
    */8?-local) why=" It is an adopted hook; if it is an older copy of Agent Harbor's, remove it and run this again." ;;
    esac
    if [ -z "$ours" ]; then
      say "$event: no $AH_FACET_NAME: $other already runs $config.$why"
      return 0
    fi
    # Its facet is there already, and stays current: a stale one refuses commits.
    say "$event: $config runs twice: from $AH_FACET_NAME and from $other.${why:- Remove the one you do not want.}"
  fi
  if { [ -z "$report" ] || { [ -n "$ours" ] && [ -z "$announced" ]; }; } &&
    ah_hooks_prek_facet_yields "$d/50-prek" &&
    [ "$(sed -n '2,4{/^# facet-config: /{p;q;};}' "$d/50-prek" 2>/dev/null)" = "# facet-config: $config" ]; then
    if [ -L "$d/50-prek" ] || ! ah_hooks_is_mine "$d/50-prek" || ah_hooks_is_writable_by_others "$d/50-prek"; then
      say "$event: the facet-dispatcher refuses $event.d/50-prek, Reprobuild's default (a link, another user's file or writable by others), and with it every $event. Remove it: $AH_FACET_NAME runs $config."
    elif [ -n "$report" ] && { [ ! -x "$holder" ] || ! ah_hooks_has_dispatcher_marker "$holder"; }; then
      say "$event: once the facet-dispatcher is in $where, $config runs twice: from $AH_FACET_NAME and from $event.d/50-prek, Reprobuild's default, which repro hooks ensure removes."
    else
      say "$event: $config runs twice for now: from $AH_FACET_NAME and from $event.d/50-prek, Reprobuild's default, which repro hooks ensure removes."
    fi
  fi
  if [ -n "$report" ]; then
    # Silent when everything is current: shell entry reports only what differs.
    if [ -n "$announced" ]; then
      :
    elif [ -n "$shared" ]; then
      cmp -s "$ah_launcher_body" "$facet" 2>/dev/null ||
        say "$event: would write the pinned launcher as $AH_FACET_NAME ($ah_launcher_reason; run just reinstall-pre-commit-hooks)."
    else
      ah_hooks_is_own_facet "$facet" && ah_hooks_render_facet "$event" "$AH_TOP" "$config" | cmp -s - "$facet" ||
        say "$event: would write $AH_FACET_NAME (run just reinstall-pre-commit-hooks)."
    fi
    ah_hooks_is_wrapper "$AH_H/$event.repro-local" && say "$event: would replace the earlier wrapper at $event.repro-local with the superseded stub (T3)."
    return 0
  fi
  # Several checkouts: the launcher this run prepared, the same bytes for
  # every event and work tree. One checkout: the body for its work tree.
  if [ -n "$shared" ]; then
    cp -- "$ah_launcher_body" "$ah_hooks_scratch/$event.facet"
  else
    ah_hooks_render_facet "$event" "$AH_TOP" "$config" >"$ah_hooks_scratch/$event.facet"
  fi || die "FAIL: $event: cannot render the facet"
  written="$(ah_hooks_put "$ah_hooks_scratch/$event.facet" "$facet" "$d/.$AH_FACET_NAME.tmp.$$")" || die "FAIL: $event: cannot write $facet"
  case "$written" in
  written)
    if [ -n "$shared" ]; then
      say "$event: wrote the pinned launcher as $event.d/$AH_FACET_NAME ($ah_launcher_reason)."
    else
      say "$event: wrote $event.d/$AH_FACET_NAME."
    fi
    ;;
  esac
  [ -z "$chained" ] ||
    say "$event: Reprobuild's earlier dispatcher (K1) holds the slot and runs the facet-dispatcher at $event.repro-local, which runs $AH_FACET_NAME."
  # T5: its leftovers of T2, now that the real facet replaced the bridge.
  if [ -e "$AH_H/$event.agent-harbor-v0" ] && ! ah_hooks_k1_aside "$slot" >/dev/null; then
    rm -f -- "$AH_H/$event.agent-harbor-v0" || die "FAIL: $event: cannot remove $AH_H/$event.agent-harbor-v0"
    say "$event: removed $event.agent-harbor-v0 (its facet replaced the bridge)."
  fi
  # T3: its earlier wrapper behind Reprobuild's earlier dispatcher now runs as the facet.
  if ah_hooks_is_wrapper "$AH_H/$event.repro-local"; then
    ah_hooks_put "$AH_HOOKS_VENDOR_DIR/facet-superseded-v1.sh" "$AH_H/$event.repro-local" "$AH_H/.$event.repro-local.tmp.$$" >/dev/null ||
      die "FAIL: $event: cannot replace the earlier wrapper at $AH_H/$event.repro-local"
    say "$event: replaced the earlier wrapper at $event.repro-local with the superseded stub (T3): it runs as $AH_FACET_NAME now."
  fi
  # T4: its saved copy of Reprobuild's earlier dispatcher, after T1.
  if [ -e "$d/90-reprobuild" ]; then
    for name in "$AH_H/$event".repro-dispatcher.saved "$AH_H/$event".repro-dispatcher.saved.*; do
      [ -f "$name" ] && ah_hooks_is_k1 "$name" || continue
      rm -f -- "$name" && say "$event: removed ${name##*/} (a saved copy of Reprobuild's earlier dispatcher, which runs as 90-reprobuild now)."
    done
  fi
  return 0
}

# Words for a kind, in a message.
ah_hooks_kind_words() {
  case "$1" in
  absent) echo "nothing" ;;
  current) echo "the facet-dispatcher" ;;
  older) echo "an older facet-dispatcher revision" ;;
  unlisted) echo "a dispatcher whose sha256 is not listed" ;;
  k1) echo "Reprobuild's earlier dispatcher" ;;
  k5) echo "Agent Harbor's earlier wrapper" ;;
  k8) echo "prek's generated shim" ;;
  k4) echo "python pre-commit's generated shim" ;;
  k6) echo "Reprobuild's repository hook" ;;
  symlink) echo "a symbolic link" ;;
  *) echo "a hook this installer does not know" ;;
  esac
}

# The checks that hold for every event file, installed or not ($1 = all in
# report mode, v0 when installing): a kept `.agent-harbor-v0` that is not K5
# (the events this run installs are checked by `ah_hooks_event`), an unlisted
# dispatcher at `<event>.legacy` (behind a framework's shim, `ah_hooks_event`
# names it) and, in report mode, a present `.unlisted-dispatcher`.
ah_hooks_global_failures() {
  local scope="$1" file event
  for file in "$AH_H"/*.agent-harbor-v0; do
    [ -e "$file" ] || continue
    event="${file##*/}"
    event="${event%.agent-harbor-v0}"
    case " $ah_hooks_events " in *" $event "*) continue ;; esac
    ah_hooks_is_wrapper "$file" || fail "$event: $file does not match K5 (Agent Harbor's earlier wrapper, byte for byte); it is left in place."
  done
  # A moved dispatcher of an event this run did not handle: one the
  # configuration does not install, or one behind another framework's shim.
  # Only where Reprobuild's dispatcher (K1) runs it: from the slot, or moved
  # aside by that shim. A leftover nothing runs refuses nothing.
  for file in "$AH_H"/*.repro-local; do
    [ -f "$file" ] || continue
    event="${file##*/}"
    event="${event%.repro-local}"
    if ah_hooks_is_k1 "$AH_H/$event" && [ ! -L "$AH_H/$event" ]; then
      case " $ah_hooks_events " in *" $event "*) continue ;; esac
    elif ! ah_hooks_k1_aside "$AH_H/$event" >/dev/null; then
      continue
    fi
    if [ -L "$file" ]; then
      ! ah_hooks_has_dispatcher_marker "$file" || ah_hooks_fail_chained_link "$event"
      continue
    fi
    case "$(ah_hooks_dispatcher_kind "$file")" in
    older) ah_hooks_repair_chained "$event" || : ;;
    unlisted) ah_hooks_fail_chained_unlisted "$event" ;;
    esac
  done
  # An unlisted dispatcher at `.legacy`: never run by this installer's doing, but a
  # framework's shim or facet may run it.
  for file in "$AH_H"/*.legacy; do
    [ -f "$file" ] || continue
    event="${file##*/}"
    event="${event%.legacy}"
    case "$(ah_hooks_kind "$AH_H/$event")" in k4 | k8) case " $ah_hooks_events " in *" $event "*) continue ;; esac ;; esac
    [ "$(ah_hooks_dispatcher_kind "$file")" != unlisted ] ||
      fail "$event: $event.legacy holds a dispatcher whose sha256 is not listed; it is left in place. Look at it, then remove it and run scripts/install-git-hooks.sh again."
  done
  [ "$scope" = all ] || return 0
  for file in "$AH_H"/*.d/.unlisted-dispatcher "$AH_H"/*.d/.unlisted-dispatcher.*; do
    [ -e "$file" ] || continue
    # An installer from before a revision was listed moved it here (another
    # branch's, in a shared hooks directory): a listed text, nothing to look at.
    case "$(ah_hooks_dispatcher_kind "$file")" in current | older) continue ;; esac
    event="${file%/*}"
    event="${event##*/}"
    fail "${event%.d}: $event/${file##*/} is present: a slot carried the facet-dispatcher's marker with an unlisted sha256 and was moved there, never run. Look at it, then delete it."
  done
}

# --- Leftovers of earlier installers and registrations ----------------------------

readonly AH_HOOKS_STALE_WRAP_MINUTES=60

ah_hooks_is_mktemp_suffix() {
  case "$1" in [A-Za-z0-9][A-Za-z0-9][A-Za-z0-9][A-Za-z0-9][A-Za-z0-9][A-Za-z0-9]) return 0 ;; esac
  return 1
}

# T5's own leftovers in H and the git common directory (install mode, one
# checkout): `<hook>.ah-wrap.[<pid>.]XXXXXX` temporaries over an hour old whose
# writer no longer runs, `.ah-install.<pid>.XXXXXX` scratch directories whose pid
# no longer runs, and the earlier private locks once nothing holds them.
ah_hooks_remove_leftovers() {
  local file name suffix pid
  while IFS= read -r -d '' file; do
    name="${file##*/}"
    suffix="${name##*.ah-wrap.}"
    pid=""
    case "$suffix" in *.*) pid="${suffix%%.*}" suffix="${suffix#*.}" ;; esac
    ah_hooks_is_mktemp_suffix "$suffix" || continue
    case "$pid" in *[!0-9]*) continue ;; esac
    [ -z "$pid" ] || ! ah_hooks_process_exists "$pid" || continue
    rm -f -- "$file" && say "removed $name (a temporary an earlier installer left)."
  done < <(find "$AH_H" -mindepth 1 -maxdepth 1 -type f -name '*.ah-wrap.*' -mmin "+$AH_HOOKS_STALE_WRAP_MINUTES" -print0 2>/dev/null)
}

# The scratch directories earlier installers left in the hooks directory itself.
ah_hooks_sweep=""
ah_hooks_remove_scratch() {
  local file pid rest
  for file in "$AH_H"/.ah-install.*; do
    [ -d "$file" ] && [ ! -L "$file" ] || continue
    rest="${file##*/.ah-install.}"
    pid="${rest%%.*}"
    [ "$pid" != "$rest" ] || continue
    ah_hooks_is_mktemp_suffix "${rest#*.}" || continue
    case "$pid" in '' | *[!0-9]*) continue ;; esac
    ! ah_hooks_process_exists "$pid" || continue
    facet_lock_check || die "FAIL: $facet_lock_reason"
    rm -rf -- "${file:?}" && say "removed ${file##*/} (a scratch directory an earlier installer left)."
  done
}

# An earlier installer's private locks, outside the hooks directory.
ah_hooks_remove_private_locks() {
  local lock pid
  lock="$AH_COMMON/ah-install-git-hooks.lock.d"
  if [ -d "$lock" ] && [ ! -L "$lock" ]; then
    pid="$(cat "$lock/pid" 2>/dev/null || true)"
    case "$pid" in
    '' | *[!0-9]*) [ -z "$(find "$lock" -prune -mmin +10 2>/dev/null)" ] || pid=gone ;;
    *) ah_hooks_process_exists "$pid" || pid=gone ;;
    esac
    [ "$pid" != gone ] || { rm -rf -- "${lock:?}" && say "removed ${lock##*/} (an earlier installer's lock; its holder no longer runs)."; }
  fi
  lock="$AH_COMMON/ah-install-git-hooks.lock"
  if [ -f "$lock" ] && [ ! -L "$lock" ] && [ ! -e "$lock.d" ]; then
    # Only when no process holds flock(2) on it; without flock(1), it stays.
    if command -v flock >/dev/null 2>&1 && flock -n "$lock" true 2>/dev/null; then
      rm -f -- "$lock" && say "removed ${lock##*/} (an earlier installer's lock)."
    fi
  fi
}

# Its own config-hook registration, if an earlier run left one: the include
# file `<git-common-dir>/facets/agent-harbor.gitconfig`, its `include.path`
# line, and any `hook.agent-harbor-<event>.*` key in the local configuration.
# Read names-only. In report mode it is named, not removed.
ah_hooks_registration() {
  local file="$AH_COMMON/facets/agent-harbor.gitconfig" value name section seen=" "
  while IFS= read -r value; do
    case "$value" in "$file" | facets/agent-harbor.gitconfig) ;; *) continue ;; esac
    if [ -n "$ah_hooks_report" ]; then
      say "would remove the include.path line for Agent Harbor's config-hook file (config hooks are off)."
    else
      git config --local --fixed-value --unset-all include.path "$value" 2>/dev/null &&
        say "removed the include.path line for Agent Harbor's config-hook file (config hooks are off)."
    fi
  done < <(git config --local --get-all include.path 2>/dev/null || true)
  while IFS= read -r name; do
    section="${name%.*}"
    case "$seen" in *" $section "*) continue ;; esac
    seen="$seen$section "
    if [ -n "$ah_hooks_report" ]; then
      say "would remove the config-hook registration $section (config hooks are off)."
    else
      git config --local --remove-section "$section" 2>/dev/null &&
        say "removed the config-hook registration $section (config hooks are off)."
    fi
  done < <(git config --local --name-only --get-regexp '^hook\.agent-harbor-' 2>/dev/null || true)
  if [ -f "$file" ] && [ ! -L "$file" ]; then
    if [ -n "$ah_hooks_report" ]; then
      say "would remove ${file#"$AH_COMMON/"} (config hooks are off)."
    else
      rm -f -- "$file" && rmdir -- "${file%/*}" 2>/dev/null || true
      say "removed ${file#"$AH_COMMON/"} (config hooks are off)."
    fi
  fi
}

# Remove its facet for an event it no longer installs ($@: the events it
# installs). Only its own real facet or pinned launcher; a bridge stays with
# its kept body.
ah_hooks_prune() {
  local facet event
  for facet in "$AH_H"/*.d/"$AH_FACET_NAME"; do
    [ -f "$facet" ] || continue
    event="${facet%/*}"
    event="${event##*/}"
    event="${event%.d}"
    case " $* " in *" $event "*) continue ;; esac
    ah_hooks_is_own_facet "$facet" || ah_hooks_is_own_launcher "$facet" || continue
    if [ -n "$ah_hooks_report" ]; then
      say "$event: would remove $event.d/$AH_FACET_NAME (the configuration no longer installs $event)."
    else
      rm -f -- "$facet" && say "$event: removed $event.d/$AH_FACET_NAME (the configuration no longer installs $event)."
    fi
  done
}

# --- Nested checkouts -------------------------------------------------------------
#
# Install (or report) the hooks of every declared submodule that carries its
# own hook configuration, by re-running this script there. Driven by the
# declared submodule list, not by a search, so a vendored or stray checkout is
# not given hooks. AH_GIT_HOOKS_NESTED makes the walk depth one. A nested
# failure is named, and fails the run.
ah_hooks_install_nested() {
  local path nested_status=0
  [ -z "${AH_GIT_HOOKS_NESTED:-}" ] || return 0
  [ -f "$AH_TOP/.gitmodules" ] || return 0
  # `--get-regexp` exits 1 when nothing matches: no submodules is no error.
  while read -r _key path; do
    [ -n "$path" ] || continue
    [ -e "$AH_TOP/$path/.git" ] || continue
    [ -f "$AH_TOP/$path/.pre-commit-config.yaml" ] || continue
    say "the nested checkout $path:"
    (cd "$AH_TOP/$path" && AH_GIT_HOOKS_NESTED=1 "$AH_HOOKS_SELF" "$@") || nested_status=1
  done < <(git config --file "$AH_TOP/.gitmodules" --get-regexp '^submodule\..*\.path$' 2>/dev/null || true)
  [ "$nested_status" -eq 0 ] || fail "the nested checkouts' run failed (above)."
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

# --- Arguments -----------------------------------------------------------------
#
# The installer passes its arguments to `prek install` (into the scratch
# directory), except `--report`, which is its own. It reads them as prek does
# (clap; crates/prek/src/cli/mod.rs, `InstallArgs` and the global options,
# prek 0.3.11): short options combine (`-ft pre-commit` is `-f -t pre-commit`),
# and in a cluster an option that takes a value takes the rest of the cluster
# (`-tpre-commit`) or else the next argument; `-t`, `-c` and `-C` take one.
# It acts on a hook type (`-t`/`--hook-type`: then it prunes no facet of an
# event not named) and on the configuration (`-c`/`--config`: the one its
# facet declares). `--git-dir` is refused.
ah_hooks_arg_hook_type=""
ah_hooks_arg_config=""
ah_hooks_report=""
ah_hooks_prek_args=()

ah_hooks_read_install_args() {
  local arg cluster option ended=""
  while [ $# -gt 0 ]; do
    arg="$1"
    shift
    if [ -n "$ended" ]; then
      ah_hooks_prek_args+=("$arg")
      continue
    fi
    case "$arg" in
    --report)
      ah_hooks_report=1
      continue
      ;;
    --) ended=1 ;;
    --hook-type=*) ah_hooks_arg_hook_type=1 ;;
    --hook-type)
      ah_hooks_arg_hook_type=1
      ah_hooks_prek_args+=("$arg")
      [ $# -eq 0 ] || {
        ah_hooks_prek_args+=("$1")
        shift
      }
      continue
      ;;
    --git-dir | --git-dir=*) die "--git-dir is not supported: this script installs into the repository's own hooks directory" ;;
    --config=*) ah_hooks_arg_config="${arg#--config=}" ;;
    --config)
      ah_hooks_prek_args+=("$arg")
      [ $# -eq 0 ] || {
        ah_hooks_arg_config="$1"
        ah_hooks_prek_args+=("$1")
        shift
      }
      continue
      ;;
    --cd | --skip | --color | --log-file)
      ah_hooks_prek_args+=("$arg")
      [ $# -eq 0 ] || {
        ah_hooks_prek_args+=("$1")
        shift
      }
      continue
      ;;
    --*) ;;
    -?*)
      cluster="${arg#-}"
      ah_hooks_prek_args+=("$arg")
      while [ -n "$cluster" ]; do
        option="${cluster%"${cluster#?}"}"
        cluster="${cluster#?}"
        case "$option" in
        t | c | C)
          [ "$option" != t ] || ah_hooks_arg_hook_type=1
          if [ -n "$cluster" ]; then
            [ "$option" != c ] || ah_hooks_arg_config="${cluster#=}"
          elif [ $# -gt 0 ]; then
            [ "$option" != c ] || ah_hooks_arg_config="$1"
            ah_hooks_prek_args+=("$1")
            shift
          fi
          cluster=""
          ;;
        esac
      done
      continue
      ;;
    esac
    ah_hooks_prek_args+=("$arg")
  done
  return 0
}

# The configuration the facet declares, relative to the work tree: `--config`'s,
# else prek's default lookup (`.pre-commit-config.yaml`, else `.yml`).
ah_hooks_config() {
  local config="$ah_hooks_arg_config"
  if [ -z "$config" ]; then
    config=.pre-commit-config.yaml
    [ -f "$AH_TOP/$config" ] || [ ! -f "$AH_TOP/.pre-commit-config.yml" ] || config=.pre-commit-config.yml
  fi
  case "$config" in
  "$AH_TOP"/*) config="${config#"$AH_TOP"/}" ;;
  /* | *$'\n'*) die "--config $config: the facet declares its configuration relative to the work tree $AH_TOP" ;;
  esac
  config="${config#./}"
  printf '%s\n' "$config"
}

main() {
  command -v git >/dev/null 2>&1 || die "git is not on PATH"
  ah_hooks_read_install_args "$@"
  command -v prek >/dev/null 2>&1 || die "prek is not on PATH; run this from the dev shell"
  local top shared config event
  top="$(git rev-parse --show-toplevel 2>/dev/null)" || die "not inside a git work tree"
  # prek reads the configuration from the working directory, which git's hooks
  # run in too: the top of the work tree.
  cd -- "$top" || die "cannot enter the work tree $top"

  trap ah_hooks_cleanup EXIT
  trap 'exit 129' HUP
  trap 'exit 130' INT
  trap 'exit 143' TERM

  local vendored
  for vendored in facet-dispatcher-v1.sh:"$AH_FACET_DISPATCHER_SHA256" facet-bridge-v1.sh:"$AH_FACET_BRIDGE_SHA256" facet-superseded-v1.sh:"$AH_FACET_SUPERSEDED_SHA256"; do
    [ "$(ah_hooks_sha256 "$AH_HOOKS_VENDOR_DIR/${vendored%%:*}" 2>/dev/null)" = "${vendored#*:}" ] ||
      die "$AH_HOOKS_VENDOR_DIR/${vendored%%:*} is missing or does not match its listed sha256; nothing was written."
  done

  ah_hooks_notice_old_submodule_recurse

  if ! ah_hooks_resolve; then
    exit 1
  fi
  if [ -z "$ah_hooks_report" ]; then
    if [ -n "$AH_H_MISSING" ]; then
      mkdir -m 0755 -- "$AH_H" || die "cannot create the hooks directory $AH_H"
      AH_H_MISSING=""
    fi
    ah_hooks_lock
    ah_hooks_stage
  elif [ -e "$AH_H/.facets.journal" ] || [ -L "$AH_H/.facets.journal" ]; then
    fail "an install into $AH_H is running or was interrupted: $AH_H/.facets.journal is open (its writer and the command that finishes it: $(sed -n '1s/^# facet-journal v1 //p' "$AH_H/.facets.journal" 2>/dev/null))."
  fi
  config="$(ah_hooks_config)" || exit 1
  ah_hooks_prek_events ${ah_hooks_prek_args[@]+"${ah_hooks_prek_args[@]}"}
  shared="$(ah_hooks_shared_reason)"
  # Several checkouts run H: the pinned launcher, or nothing changed in H.
  if [ -n "$shared" ] && [ -z "$AH_H_MISSING" ]; then
    ah_hooks_launcher_prepare "$config"
    [ "$ah_launcher_state" != ready ] || ah_hooks_launcher_apply
    case "$ah_launcher_state" in
    unavailable) say "no pinned launcher for this shared hooks directory ($shared): $ah_launcher_reason. No facet in it is changed; a $AH_FACET_NAME already in place stays." ;;
    failed) fail "no pinned launcher for this shared hooks directory ($shared): $ah_launcher_reason. No facet in it is changed; a $AH_FACET_NAME already in place stays." ;;
    ready) [ "$ah_launcher_copy_action" != diverged ] || fail "$ah_launcher_copy_conflict. The launcher is written from this checkout's row for this system, which the copy holds too." ;;
    esac
  fi
  if [ -n "$AH_H_MISSING" ]; then
    for event in $ah_hooks_events; do
      say "$event: would create $AH_H, write the facet-dispatcher and $AH_FACET_NAME."
    done
  else
    for event in $ah_hooks_events; do
      ah_hooks_event "$event" "$shared" "$config"
    done
    if [ -n "$ah_hooks_report" ]; then
      ah_hooks_global_failures all
    else
      ah_hooks_global_failures v0
    fi
    if [ -z "$shared" ] || [ "$ah_launcher_state" = ready ]; then
      if [ -z "$ah_hooks_report" ]; then
        ah_hooks_remove_leftovers
        ah_hooks_remove_private_locks
        ah_hooks_sweep=yes
      fi
      # Only where one checkout runs H: in a shared one, each work tree's
      # configuration names its own events, and the launcher serves them all,
      # so one configuration's list never removes a launcher.
      # shellcheck disable=SC2086 # the event names are words.
      [ -n "$shared" ] || [ -n "$ah_hooks_arg_hook_type" ] || ah_hooks_prune $ah_hooks_events
    fi
  fi
  ah_hooks_apply
  ah_hooks_registration
  ah_hooks_cleanup
  ah_hooks_install_nested "$@"
  exit "$ah_hooks_status"
}

ah_hooks_events=""

main "$@"
