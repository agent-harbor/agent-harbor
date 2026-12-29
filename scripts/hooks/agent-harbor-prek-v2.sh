#!/bin/sh
# facet-config: -
# Agent Harbor's pinned launcher, template agent-harbor-prek-v2
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Agent Harbor's facet `50-agent-harbor` for a hooks directory that several
# work trees run: a main checkout and its linked worktrees
# (specs/Repository-Git-Hooks.md, "Agent Harbor's facet"). The rules are those
# of a pinned launcher in Reprobuild's hook specification, §"Facet
# Composition":
#
#   * Its bytes come from no tree. This file is the TEMPLATE, with its two
#     per-install lines written as placeholders: line 2, `# facet-config: -`,
#     and the line `PREK=@PREK@`. An installer writes the launcher by
#     substituting a configuration path this template lists and a listed
#     store path of prek (scripts/hooks/pinned-launcher-lib.sh); a checker
#     compares by substituting, never by parsing a body.
#   * The configuration paths it may declare: `.pre-commit-config.yaml`.
#   * It executes no file of any work tree, evaluates no flake and never
#     enters or evaluates a dev shell. It runs the pinned prek with the
#     configuration of the work tree git runs the hook in, and prek then runs
#     that work tree's own checks. Their tools come from the environment the
#     git command was started in.
#   * It fails closed on a blocking event, naming what is missing: the
#     pinned prek (its closure is gone), the configuration, or a check's tool.
#     On a post-* event it reports and exits 0. It never falls back to a prek
#     on PATH or in a tree.
#
# Do not edit an installed copy: the installer writes it again from the
# template. Editing the template changes its listed sha256.

# One compound command, parsed whole before any of it runs: a reinstall that
# replaces this file while the hook runs cannot change what it executes.
{
PREK=@PREK@

ah_event=${0%/*}
ah_event=${ah_event##*/}
ah_event=${ah_event%.d}
case $ah_event in
post-*) ah_blocking=0 ;;
*) ah_blocking=1 ;;
esac
# What a refused git command is run again as. A merge refused at
# pre-merge-commit is concluded by git commit; the message hooks and pre-rebase
# also run for commands that are continued instead (cherry-pick, rebase, pull).
case $ah_event in
pre-commit | pre-merge-commit) ah_what="git commit" ;;
pre-push) ah_what="git push" ;;
*) ah_what="git command" ;;
esac

# Each message line goes to stderr; a blocking event then exits 1, a post-*
# event says that it does not block and exits 0.
ah_say() {
  for ah_line in "$@"; do
    printf 'git hook %s: %s\n' "$ah_event" "$ah_line" >&2
  done
}
ah_stop() {
  ah_say "$@"
  if [ "$ah_blocking" = 1 ]; then
    exit 1
  fi
  printf 'git hook %s: reported only: a %s hook does not block.\n' "$ah_event" "$ah_event" >&2
  exit 0
}

# How to run the git command again with the dev shell's tools: a command to
# copy, alone on its line, for pre-commit and pre-push. The arguments git was
# given are not known here, but the folder it was started in is (GIT_PREFIX):
# the command goes there first, since the caller may stand in another
# repository (git -C). It is printed only where it can work: a flake nix can
# read (tracked by git), in a checkout found from its folder, at a path that is
# neither read as something else by nix (`#`, `?`) nor changed by a terminal.
ah_again() {
  if [ "$ah_blocking" = 0 ]; then
    ah_say "Start git from the repository's dev shell to give its checks their tools."
    return 0
  fi
  ah_from=$ah_top/${GIT_PREFIX:-}
  ah_from=${ah_from%/}
  ah_quoted=
  case $ah_event:$ah_top in
  *[[:cntrl:]]* | *"#"* | *"?"*) ;;
  pre-commit:* | pre-push:*)
    case ${GIT_PREFIX:-} in *[[:cntrl:]]* | .. | ../* | */../* | */..) ah_from= ;; esac
    if [ -n "$ah_from" ] && [ -d "$ah_from" ] && [ -e "$ah_top/.git" ] && [ -f "$ah_top/flake.nix" ] &&
      git ls-files --error-unmatch -- flake.nix >/dev/null 2>&1; then
      ah_quoted=$(printf '%s\n' "$ah_top" | sed "s/'/'\\\\''/g")
      ah_from=$(printf '%s\n' "$ah_from" | sed "s/'/'\\\\''/g")
    fi
    ;;
  esac
  if [ -z "$ah_quoted" ] || [ -z "$ah_from" ]; then
    ah_say "To get the dev shell's tools, enter the repository's dev shell and run the $ah_what again."
    return 0
  fi
  ah_say "To run it with the dev shell's tools, use this command, with the arguments you gave $ah_what in place of the dots:"
  printf "\n    cd '%s' && nix develop '%s' -c %s ...\n\n" "$ah_from" "$ah_quoted" "$ah_what" >&2
}

# The launcher's own commands (git, mktemp, mkdir, tee, cat, grep, sed, awk,
# rm, rmdir) are looked up only in PATH entries that are absolute and lie in no
# git work tree: a dev shell puts the checkout's own directories (`dev-bin`,
# `node_modules/.bin`) first on PATH, and a file of a work tree is never one of
# the launcher's commands. Only shell builtins run until PATH is set. The
# checks get the PATH the git command was started with.
ah_path=$PATH
ah_safe_path=
ah_rest=$PATH:
while [ -n "$ah_rest" ]; do
  ah_entry=${ah_rest%%:*}
  ah_rest=${ah_rest#*:}
  case $ah_entry in
  /*) ;;
  *) continue ;;
  esac
  ah_dir=$(cd -P -- "$ah_entry" 2>/dev/null && pwd -P) || continue
  ah_in_tree=
  while :; do
    if [ -e "$ah_dir/.git" ]; then
      ah_in_tree=1
      break
    fi
    [ -n "$ah_dir" ] && [ "$ah_dir" != / ] || break
    ah_dir=${ah_dir%/*}
  done
  [ -n "$ah_in_tree" ] || ah_safe_path=$ah_safe_path${ah_safe_path:+:}$ah_entry
done
PATH=$ah_safe_path

# The events prek serves (`prek hook-impl --hook-type`, prek 0.3).
case $ah_event in
commit-msg | post-checkout | post-commit | post-merge | post-rewrite | pre-commit | pre-merge-commit | pre-push | pre-rebase | prepare-commit-msg) ;;
*) ah_stop "Agent Harbor's pinned launcher $0 serves no $ah_event hook (prek has no such hook type); refusing." ;;
esac

# The pinned prek. The installer wrote an absolute store path here; a path
# that is gone counts as a missing tool.
case $PREK in
/nix/store/?*) ;;
*) ah_stop "Agent Harbor's pinned launcher $0 names no pinned prek (PREK=$PREK); refusing." \
  "Run Agent Harbor's installer (scripts/install-git-hooks.sh) to write the launcher again." ;;
esac
ah_prek=$PREK/bin/prek
# A closure partly gone (prek's loader or a library removed) cannot start
# prek either: it counts as missing too.
if [ ! -x "$ah_prek" ] || ! "$ah_prek" --version >/dev/null 2>&1; then
  ah_stop "Agent Harbor's pinned prek $PREK is missing: its closure is gone from the store." \
    "Run repro health --fix, or Agent Harbor's installer (scripts/install-git-hooks.sh), to restore the pinned framework." \
    "A prek on PATH or in the work tree is never used in its place."
fi

# The configuration this launcher declares on its line 2, read from its own
# file: one of the paths the template lists, relative to the work tree.
ah_line1= ah_line2=
{ IFS= read -r ah_line1 && IFS= read -r ah_line2; } <"$0" || :
case $ah_line2 in
'# facet-config: .pre-commit-config.yaml') ah_config_rel=.pre-commit-config.yaml ;;
*) ah_stop "Agent Harbor's pinned launcher $0 declares no configuration it may run (line 2: $ah_line2); refusing." \
  "Run Agent Harbor's installer (scripts/install-git-hooks.sh) to write the launcher again." ;;
esac

# The work tree git runs the hook in, resolved as the dispatcher resolves it.
ah_top=
if ah_raw=$(git rev-parse --show-toplevel 2>/dev/null) && [ -n "$ah_raw" ]; then
  ah_top=$(cd -P -- "$ah_raw" 2>/dev/null && pwd -P) || ah_top=
fi
[ -n "$ah_top" ] ||
  ah_stop "Agent Harbor's pinned launcher $0 cannot tell which work tree git runs it in (git rev-parse --show-toplevel failed)."

# The configuration it declares, by its fixed relative path.
ah_config=$ah_top/$ah_config_rel
if [ ! -f "$ah_config" ] || [ ! -r "$ah_config" ]; then
  ah_stop "the configuration $ah_config is missing or unreadable, so Agent Harbor's checks cannot run in $ah_top." \
    "Restore it (git checkout -- $ah_config_rel) and run the $ah_what again."
fi
cd "$ah_top" || ah_stop "cannot enter the work tree $ah_top."

# prek's output is shown as it comes and kept, to name a check whose tool is
# missing; its status is kept in a file, since a pipeline's is tee's. prek is
# given an empty private hook directory: it runs `<hook dir>/<event>.legacy`
# when one exists, and a file in `<event>.d` is run only by the dispatcher,
# after its checks.
ah_tmp=$(mktemp -d "${TMPDIR:-/tmp}/ah-launcher.XXXXXX") ||
  ah_stop "cannot create a temporary directory in ${TMPDIR:-/tmp}."
trap 'rm -f -- "$ah_tmp/out" "$ah_tmp/err" "$ah_tmp/rc"; rmdir -- "$ah_tmp/hooks" "$ah_tmp" 2>/dev/null' EXIT
trap 'exit 129' HUP
trap 'exit 130' INT
trap 'exit 143' TERM
mkdir -- "$ah_tmp/hooks" || ah_stop "cannot create a directory in $ah_tmp."
# prek sees a pipe and prints without colour. It is not told to use colour: it
# would then give each check a terminal, which changes how checks run.
{
  {
    {
      PATH=$ah_path "$ah_prek" hook-impl --config "$ah_config" --hook-dir "$ah_tmp/hooks" \
        --script-version 4 --hook-type="$ah_event" -- "$@"
      echo "$?" >"$ah_tmp/rc"
    } 2>&1 1>&3 3>&- | tee "$ah_tmp/err" >&2
  } 3>&1
} | tee "$ah_tmp/out"
ah_status=$(cat "$ah_tmp/rc" 2>/dev/null)
case $ah_status in
'' | *[!0-9]*) ah_status=1 ;;
esac
[ "$ah_status" = 0 ] && exit 0

# A check whose program could not be started: prek names the check, and the
# tool is the first word of its `entry` in the configuration, which is read
# here as text and never executed.
ah_hook=$(sed -n 's/^.*Failed to run hook `\([^`]*\)`.*$/\1/p' "$ah_tmp/err" 2>/dev/null | sed -n 1p)
if [ -n "$ah_hook" ] && grep -q '(os error 2)' "$ah_tmp/err" 2>/dev/null; then
  ah_tool=$(awk -v want="$ah_hook" '
    BEGIN { item = -1 }
    function value(s) {
      sub(/^[^:]*:[ \t]*/, "", s); sub(/[ \t]+#.*$/, "", s); sub(/[ \t]+$/, "", s)
      if (s ~ /^".*"$/ || s ~ /^\047.*\047$/) s = substr(s, 2, length(s) - 2)
      return s
    }
    function done() { if (id == want && entry != "") { print entry; found = 1; exit } }
    {
      line = $0; match(line, /^[ \t]*/); ind = RLENGTH
      # A list item that is a mapping (`- key: ...`) starts a check or a
      # repo; a line indented no deeper than it ends it.
      if (line ~ /^[ \t]*-[ \t]+[A-Za-z_][A-Za-z0-9_-]*:([ \t]|$)/) {
        done(); item = ind; id = ""; entry = ""
        sub(/^[ \t]*-[ \t]+/, "", line); ind = item + 1
      } else if (line !~ /^[ \t]*(#|$)/ && ind <= item) {
        done(); item = -1
      }
      if (item >= 0 && ind > item) {
        if (line ~ /^[ \t]*id:/) id = value(line)
        else if (line ~ /^[ \t]*entry:/) { entry = value(line); split(entry, w, /[ \t]+/); entry = w[1] }
      }
    }
    END { if (!found) done() }
  ' "$ah_config" 2>/dev/null)
  case $ah_tool in
  */*)
    ah_say "the check $ah_hook could not start: $ah_tool, or the interpreter its first line names, does not exist (prek exited with status $ah_status)."
    ah_stop
    ;;
  '' | '|'* | '>'*)
    ah_say "the check $ah_hook could not start a program it runs, which is not on PATH in this environment (prek exited with status $ah_status)." ;;
  *)
    ah_say "the check $ah_hook could not start: its tool $ah_tool is not on PATH in this environment (prek exited with status $ah_status)." ;;
  esac
  ah_again
  ah_stop
fi
# prek reports a failed check's status on a line of its own, coloured when the
# user's settings force it; what the check printed is indented.
if sed "s,$(printf '\033')\[[0-9;]*m,,g" "$ah_tmp/out" 2>/dev/null | grep -q '^- exit code: 127$'; then
  ah_say "a check exited with status 127 (a command it runs was not found), which may be a tool of the dev shell."
  ah_again
fi
[ "$ah_blocking" = 1 ] && exit "$ah_status"
printf 'git hook %s: prek exited with status %s; reported only: a %s hook does not block.\n' "$ah_event" "$ah_status" "$ah_event" >&2
exit 0
}
