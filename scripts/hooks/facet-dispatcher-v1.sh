#!/bin/sh
# facet-dispatcher v1 revision 5
# The owner-neutral git hook dispatcher (reprobuild spec CLI/hooks.md, "Facet
# Composition"). Every tool that installs facets ships this file byte for
# byte; this script, not the prose around it, is the normative behaviour.
# Edit it only by publishing a new revision of the spec.
self=$0
event=${self##*/}
event=${event%.legacy}
event=${event%.repro-local}
case $event in
pre-commit|prepare-commit-msg|commit-msg|pre-merge-commit|pre-push|pre-rebase|pre-applypatch|applypatch-msg|pre-auto-gc|push-to-checkout|sendemail-validate|update|pre-receive|reference-transaction) blocking=1 ;;
post-commit|post-checkout|post-merge|post-rewrite|post-applypatch|post-receive|post-update|post-index-change) blocking=0 ;;
*) echo "facet-dispatcher: $event is not an event this dispatcher serves" >&2; exit 1 ;;
esac
hooks=${self%/*}
dir=$hooks/$event.d
refuse() { echo "facet-dispatcher: $event: $1" >&2; exit 1; }
# An open journal: an installer was interrupted, so the facets may be a mix of two sets. Nothing
# else is looked at first, and nothing is touched. Its line 1 names its writer and what resumes it.
journal=$hooks/.facets.journal
if [ -e "$journal" ] || [ -L "$journal" ]; then
  first=
  [ -f "$journal" ] && [ -r "$journal" ] && IFS= read -r first <"$journal"
  # In a subshell, so that LC_ALL=C (bytes) stays there.
  if (LC_ALL=C; case $first in *[!\ -~]*) exit 0 ;; esac; exit 1); then
    first="its first line is not printable; see the file"
  else
    case $first in
    '# facet-journal v1 '?*) first="its writer and the command that resumes it: ${first#'# facet-journal v1 '}" ;;
    *) first="it does not say which installer wrote it" ;;
    esac
  fi
  printf '%s\n' "facet-dispatcher: $event: an install into $hooks was interrupted (journal $journal; $first)" >&2
  [ "$blocking" = 1 ] && exit 1
  exit 0
fi
[ -L "$self" ] && refuse "the hook file $self is a symbolic link; refusing"
if [ "${FACET_DISPATCHER-}" = "v1:$hooks:$event" ]; then
  refuse "the dispatcher was called again from one of its own facets; refusing"
fi
FACET_DISPATCHER=v1:$hooks:$event
export FACET_DISPATCHER
[ -e "$dir" ] || [ -L "$dir" ] || exit 0
[ -L "$dir" ] && refuse "$dir is a symbolic link; refusing"
[ -d "$dir" ] || refuse "$dir is not a directory; refusing"
# The dispatcher's own commands (id, find, git, mktemp, cat, rm) never come from the work tree or
# from the hooks directory: until PATH is cut down to entries outside both, only shell built-ins
# run. The work tree is GIT_WORK_TREE, else the folder the hook was started in; where git names
# another one (core.worktree), what is left is checked against that too, below. Folders are
# compared by identity: one can be spelled in several ways. The facets get the caller's PATH.
stop() {
  if [ "$blocking" = 1 ]; then refuse "$1; refusing"; fi
  echo "facet-dispatcher: $event: $1; no facet is run" >&2
  exit 0
}
abs() { (CDPATH= command cd -P -- "$1" 2>/dev/null && command pwd -P) ; } # bash may import a `cd`
within() { # whether the resolved folder $1 is the folder $2 or lies below it
  up=$1
  while :; do
    [ "$up" -ef "$2" ] && return 0
    case $up in ?*/*) up=${up%/*} ;; *) return 1 ;; esac
  done
}
ownhooks=$(abs "$hooks") || stop "the hooks directory $hooks cannot be resolved"
tree=$(abs "${GIT_WORK_TREE:-.}") || stop "the work tree ${GIT_WORK_TREE:-.} cannot be resolved"
callpath=${PATH-}
safepath=
rest=$callpath:
while [ -n "$rest" ]; do
  entry=${rest%%:*}
  rest=${rest#*:}
  case $entry in
  /*) ;;
  *) continue ;;
  esac
  case :$safepath: in *:"$entry":*) continue ;; esac
  real=$(abs "$entry") || continue
  if within "$real" "$ownhooks" || within "$real" "$tree"; then continue; fi
  safepath=$safepath${safepath:+:}$entry
done
[ -n "$safepath" ] || stop "PATH names no directory outside the work tree $tree"
PATH=$safepath
uid=$(id -u) || refuse "cannot tell the user running the hook"
owned() { [ -n "$(find "$1" -prune -user "$uid" 2>/dev/null)" ]; }
owned "$dir" || refuse "$dir is not owned by the user running the hook; refusing"
[ -z "$(find "$dir" -prune -perm -0002 2>/dev/null)$(find "$dir" -prune -perm -0020 2>/dev/null)" ] ||
  refuse "$dir is group- or world-writable; refusing"
# The hooks directory must not lie in the work tree outside the git directory (tracked content).
# Every path is resolved here (cd -P, pwd -P, in a subshell, its status checked), never through
# `--path-format`; anything that cannot be resolved to an absolute path refuses (a blocking event)
# or is reported (a post-* event): it never passes unchecked.
unresolved() {
  if [ "$blocking" = 1 ]; then refuse "$1"; fi
  echo "facet-dispatcher: $event: $1; not checked" >&2
}
bare=$(git rev-parse --is-bare-repository 2>/dev/null); grc=$?
if [ "$grc" != 0 ] || { [ "$bare" != true ] && [ "$bare" != false ]; }; then
  unresolved "git cannot answer for this repository (status $grc), so the hooks directory's place is unknown"
elif [ "$bare" = false ]; then
  top=$(git rev-parse --show-toplevel 2>/dev/null) || top=
  common=$(git rev-parse --git-common-dir 2>/dev/null) || common=
  realhooks=$(abs "$hooks") || realhooks=
  realtop=
  realcommon=
  [ -n "$top" ] && { realtop=$(abs "$top") || realtop=; }
  [ -n "$common" ] && { realcommon=$(abs "$common") || realcommon=; }
  case $realhooks:$realtop:$realcommon in
  /*:/*:/*)
    if ! [ "$realtop" -ef "$tree" ]; then
      rest=$safepath:
      while [ -n "$rest" ]; do
        entry=${rest%%:*}
        rest=${rest#*:}
        real=$(abs "$entry") || continue
        ! within "$real" "$realtop" || stop "PATH names $entry, inside the work tree $realtop, and the hook was started in $tree"
      done
    fi
    case $realhooks/ in
    "$realcommon"/*) ;;
    "$realtop"/*) refuse "the hooks directory lies inside the work tree $realtop, outside its git directory (tracked content); refusing" ;;
    esac ;;
  *) unresolved "the hooks directory, the work tree or the git directory does not resolve to an absolute path" ;;
  esac
fi
names=$(CDPATH= command cd -- "$dir" && LC_ALL=C && export LC_ALL && for f in [0-9][0-9]-*; do
  [ "$f" = '[0-9][0-9]-*' ] || printf '%s\n' "$f"
done) || refuse "cannot list $dir"
stdin=
case $event in
pre-push|pre-receive|post-receive|post-rewrite|reference-transaction)
  stdin=$(mktemp "${TMPDIR:-/tmp}/facet-dispatcher.XXXXXX") || refuse "no temporary file to replay the input"
  trap 'rm -f -- "$stdin"' EXIT
  trap 'exit 129' HUP
  trap 'exit 130' INT
  trap 'exit 143' TERM
  cat >"$stdin" || refuse "cannot read the input"
  ;;
esac
status=0
fail() {
  echo "facet-dispatcher: $event facet $1; refusing it" >&2
  [ "$blocking" = 1 ] && exit 1
  [ "$status" = 0 ] && status=1
}
set -f
for name in $names; do
  set +f
  f=$dir/$name
  owner=${name#??-}
  case $name in
  [0-9][0-9]-[a-z]*) ;;
  *) echo "facet-dispatcher: skipping $f: not a facet name" >&2; set -f; continue ;;
  esac
  case $owner in
  *[!a-z0-9-]*|*-) echo "facet-dispatcher: skipping $f: not a facet name" >&2; set -f; continue ;;
  esac
  if [ -L "$f" ] || [ ! -f "$f" ] || [ ! -r "$f" ]; then fail "$name is not a readable regular file"; set -f; continue; fi
  if ! owned "$f"; then fail "$name is not owned by the user running the hook"; set -f; continue; fi
  if [ -n "$(find "$f" -prune -perm -0002 2>/dev/null)$(find "$f" -prune -perm -0020 2>/dev/null)" ]; then
    fail "$name is group- or world-writable"; set -f; continue
  fi
  first=
  IFS= read -r first <"$f" || :
  interp=/bin/sh
  arg=
  case $first in
  '#!'*)
    IFS=' 	' read -r interp arg <<FACET_DISPATCHER_SHEBANG
${first#??}
FACET_DISPATCHER_SHEBANG
    case $interp in
    /*) ;;
    *) fail "$name names no absolute interpreter"; set -f; continue ;;
    esac
    ;;
  esac
  if [ -n "$stdin" ]; then
    if [ -n "$arg" ]; then PATH=$callpath "$interp" "$arg" "$f" "$@" <"$stdin"; else PATH=$callpath "$interp" "$f" "$@" <"$stdin"; fi
  else
    if [ -n "$arg" ]; then PATH=$callpath "$interp" "$arg" "$f" "$@"; else PATH=$callpath "$interp" "$f" "$@"; fi
  fi
  rc=$?
  if [ "$rc" != 0 ]; then
    [ "$blocking" = 1 ] && exit "$rc"
    [ "$status" = 0 ] && status=$rc
  fi
  set -f
done
set +f
exit "$status"
