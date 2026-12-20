#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Helpers for code that root runs on a developer's behalf.
#
# A process running as the developer can rewrite anything the developer owns:
# the checkout, its build directory, $HOME, a dev shell's PATH entries. So a
# sudoers rule that names such a file, or a root process that resolves a tool
# through such a directory, hands root to every one of those processes (build
# scripts, package hooks, coding agents, a malicious commit). The helpers here
# keep root's inputs on files and directories that only root can change:
#
#   - AH_ROOT_PATH_CANDIDATES / ah_root_path: a fixed PATH made of system
#     directories that root owns, never the caller's PATH;
#   - ah_root_owned_dir_chain_ok / ah_root_owned_file_ok: every directory from
#     the file up to / is root-owned and writable by root alone;
#   - ah_resolve_root_tool: resolve a tool on that PATH only;
#   - AH_ROOT_INSTALL_PREFIX: where the sudoers drop-ins' root-owned copies are
#     installed (scripts/manage-agent-iteration-sudoers.sh,
#     scripts/manage-bpf-debug-sudoers.sh);
#   - ah_sudoers_word_ok: a value that is safe to splice into a sudoers line;
#   - ah_sudo_command / ah_sudo: sudo by an absolute, root-owned path, never
#     the one first on the caller's PATH;
#   - ah_run_as_real_user: run a step on a developer path as the developer;
#   - ah_root_state_dir_for_workspace / ah_prepare_root_state_dir: the
#     root-owned directory where root keeps its own state (daemon records),
#     never next to the developer's socket.
#
# specs/Privileged-Session-Prerequisites.md states the rule this enforces: a
# caller-selected or developer-writable artifact never runs as host root.
#
# Linux and macOS (GNU or BSD stat). Sourcing it has no side effects.

# System directories root's tools come from, in lookup order. NixOS first:
# its setuid wrappers (sudo, mount, umount, fusermount3) live in
# /run/wrappers/bin and its system profile in /run/current-system/sw/bin; the
# rest is the usual FHS root PATH, plus OpenZFS's macOS directory. Nothing
# here is per-user, per-checkout or per-shell. ah_root_path drops the entries
# that do not exist on this host or that someone other than root could write
# (a Homebrew /usr/local/bin owned by the user, for one).
AH_ROOT_PATH_CANDIDATES="/run/wrappers/bin:/run/current-system/sw/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin:/usr/local/zfs/bin"

# Root-owned directory that holds the installed copies the sudoers drop-ins
# name. Each drop-in gets one subdirectory per worktree.
AH_ROOT_INSTALL_PREFIX="/usr/local/libexec/agent-harbor"

# The directories the ownership checks below take `stat` and `readlink` from,
# in order: fixed system locations only (the usual FHS ones, macOS's /usr/bin,
# NixOS's system profile). Never AH_ROOT_PATH_CANDIDATES as a whole: those
# are the very directories being checked, and one of them may be writable by
# the developer (a Homebrew /usr/local/bin owned by the user), where a planted
# `stat` printing "0 755" would vouch for its own directory. Both tools must
# come from the same directory, and that pair must pass the ownership checks
# run with itself (ah_trusted_tools_init); otherwise every check fails.
AH_TRUSTED_TOOL_DIRS="/usr/bin /bin /run/current-system/sw/bin"
# Set by ah_trusted_tools_init; never taken from the environment.
AH_STAT_BIN=""
AH_READLINK_BIN=""

# Pick the stat/readlink pair (see AH_TRUSTED_TOOL_DIRS). Idempotent; fails
# when no candidate directory holds a root-owned pair.
ah_trusted_tools_init() {
  # The callers may have IFS set to ':' (ah_root_path); the list is
  # space-separated.
  local dir IFS=' '
  [ -z "$AH_STAT_BIN" ] || return 0
  for dir in $AH_TRUSTED_TOOL_DIRS; do
    [ -x "$dir/stat" ] && [ -x "$dir/readlink" ] || continue
    AH_STAT_BIN="$dir/stat"
    AH_READLINK_BIN="$dir/readlink"
    if ah_root_owned_file_ok "$dir/stat" && ah_root_owned_file_ok "$dir/readlink"; then
      return 0
    fi
  done
  AH_STAT_BIN=""
  AH_READLINK_BIN=""
  return 1
}

# Print "<uid> <octal mode>" for PATH, without following a final symlink.
# GNU stat first, BSD/macOS stat second, by the absolute path
# ah_trusted_tools_init chose: neither the caller's PATH nor the candidate
# directories being checked can supply it.
ah_stat_uid_mode() {
  local path="$1"
  ah_trusted_tools_init || return 1
  "$AH_STAT_BIN" -c '%u %a' -- "$path" 2>/dev/null ||
    "$AH_STAT_BIN" -f '%u %Lp' -- "$path" 2>/dev/null
}

# Succeed when DIR, after resolving symlinks, and every directory above it are
# owned by uid 0 and writable by root alone. An ancestor may be group- or
# world-writable only when it is sticky (/tmp-style, e.g. /nix/store): others
# can then add entries there but cannot replace root's. DIR itself must never
# be writable by anyone else, sticky or not, or anyone could add a tool to it.
ah_root_owned_dir_chain_ok() {
  local resolved current meta uid mode
  ah_trusted_tools_init || return 1
  resolved="$(cd -P -- "$1" 2>/dev/null && pwd -P)" || return 1
  current="$resolved"
  while :; do
    meta="$(ah_stat_uid_mode "$current")" || return 1
    uid="${meta%% *}"
    mode="${meta##* }"
    [ "$uid" = "0" ] || return 1
    if ((8#$mode & 8#022)); then
      [ "$current" != "$resolved" ] || return 1
      ((8#$mode & 8#1000)) || return 1
    fi
    [ "$current" = "/" ] && break
    current="${current%/*}"
    [ -n "$current" ] || current="/"
  done
}

# Succeed when FILE is a regular file (symlinks resolved) owned by uid 0,
# writable by root alone, in a directory that passes
# ah_root_owned_dir_chain_ok. Also checks each symlink hop's directory, so a
# root-owned file reached through a developer-owned symlink is refused.
ah_root_owned_file_ok() {
  local path="$1" dir base meta hops=0
  ah_trusted_tools_init || return 1
  while :; do
    dir="${path%/*}"
    [ -n "$dir" ] || dir="/"
    base="${path##*/}"
    ah_root_owned_dir_chain_ok "$dir" || return 1
    dir="$(cd -P -- "$dir" && pwd -P)" || return 1
    path="${dir%/}/$base"
    [ -L "$path" ] || break
    hops=$((hops + 1))
    [ "$hops" -le 16 ] || return 1
    local target
    ah_trusted_tools_init || return 1
    target="$("$AH_READLINK_BIN" -- "$path")" || return 1
    case "$target" in
    /*) path="$target" ;;
    *) path="$dir/$target" ;;
    esac
  done
  [ -f "$path" ] || return 1
  meta="$(ah_stat_uid_mode "$path")" || return 1
  [ "${meta%% *}" = "0" ] || return 1
  ((8#${meta##* } & 8#022)) && return 1
  return 0
}

# Print the fixed root PATH for this host: the candidates that exist and pass
# ah_root_owned_dir_chain_ok, in order. Never includes the caller's PATH.
ah_root_path() {
  local entry out="" IFS=:
  for entry in $AH_ROOT_PATH_CANDIDATES; do
    [ -d "$entry" ] || continue
    ah_root_owned_dir_chain_ok "$entry" || continue
    out="${out:+$out:}$entry"
  done
  printf '%s\n' "$out"
}

# Print the absolute path under which NAME is found on the fixed root PATH,
# as found (not symlink-resolved, so /run/current-system/sw/bin/bash stays
# valid across NixOS generations), when it passes ah_root_owned_file_ok.
# Fails when the tool is missing or something other than root could change it.
ah_resolve_root_tool() {
  local name="$1" root_path found
  case "$name" in
  */* | "") return 1 ;;
  esac
  root_path="$(ah_root_path)"
  [ -n "$root_path" ] || return 1
  found="$(PATH="$root_path" command -v -- "$name" 2>/dev/null)" || return 1
  case "$found" in
  /*) ;;
  *) return 1 ;;
  esac
  ah_root_owned_file_ok "$found" || return 1
  printf '%s\n' "$found"
}

# Resolve what a generated wrapper runs, on the fixed root PATH: sets
# AH_WRAPPER_BASH and AH_WRAPPER_ENV (absolute paths of a root-owned bash and
# env, ah_resolve_root_tool) and AH_WRAPPER_PATH (ah_root_path). Fails, with a
# message, when either tool is missing.
# shellcheck disable=SC2034 # The installers that source this library read the three.
ah_resolve_wrapper_tools() {
  AH_WRAPPER_PATH="$(ah_root_path)"
  if ! AH_WRAPPER_BASH="$(ah_resolve_root_tool bash)" || ! AH_WRAPPER_ENV="$(ah_resolve_root_tool env)"; then
    echo "ERROR: no root-owned bash and env on the system PATH ($AH_ROOT_PATH_CANDIDATES)." >&2
    return 1
  fi
}

# Succeed when VALUE can be spliced into a sudoers line as a user name,
# command path component or alias suffix without quoting: letters, digits,
# dot, underscore and hyphen, not starting with a hyphen. Sudoers gives
# meaning to , : = \ ! % # " ( ) and white space, and a user name of ALL would
# grant every user.
ah_sudoers_word_ok() {
  local value="$1"
  [[ "$value" =~ ^[A-Za-z0-9_.][A-Za-z0-9_.-]*$ ]] || return 1
  [ "$value" != "ALL" ]
}

# Succeed when TEXT can be spliced into a sudoers comment line, that is, when
# it contains no control character. sudoers ends a line at a newline, so TEXT
# with one in it would end the comment and start a line TEXT chooses (such as
# `<user> ALL=(ALL) NOPASSWD: ALL`, which visudo accepts). A carriage return
# or an escape sequence has no place in a comment either. On failure, prints
# why, naming WHAT (e.g. "the checkout path").
ah_sudoers_comment_text_ok() {
  local what="$1" text="$2"
  case "$text" in
  *[[:cntrl:]]*)
    printf 'ERROR: %s contains a control character, which would end the sudoers comment line it goes into: %q\n' "$what" "$text" >&2
    return 1
    ;;
  esac
  return 0
}

# The directory sudo reads drop-ins from (`@includedir`). Never taken from the
# environment (tests set it after sourcing this file).
AH_SUDOERS_DIR="/etc/sudoers.d"

# The drop-ins the installers manage, one kind per entry:
# "<name prefix in AH_SUDOERS_DIR>|<install directory prefix in
# AH_ROOT_INSTALL_PREFIX>|<command that removes one, given its workspace
# identifier or --all>". The workspace identifier follows each prefix. Earlier
# versions of the installers used the same drop-in names.
AH_MANAGED_DROP_INS=(
  "ah-agent-iteration-|iteration-|just disable-agent-iteration-on-daemon"
  "ah-bpf-debug-|bpf-debug-|just disable-bpf-debug-on-daemon"
)

# Run scripts/check_sudoers_dropins.py (CHECKER) on the sudoers fragment TEXT
# as the developer, with REPO_ROOT (optional) as a checkout no rule may point
# into. Prints each refused line as "line N: reason". Returns 0 when the
# checker accepts the fragment, 1 when it refuses it, and 2 when it could not
# run (the reason is printed on stderr).
ah_drop_in_problems() {
  local checker="$1" text="$2" repo_root="${3:-}" python file out rc line
  local -a args=()
  python="$(command -v python3)" || {
    echo "ERROR: python3 is needed to run $checker." >&2
    return 2
  }
  [ -n "$repo_root" ] && args=(--repo-root "$repo_root")
  file="$(mktemp)" || return 2
  printf '%s\n' "$text" >"$file"
  out="$("$python" "$checker" "${args[@]+"${args[@]}"}" "$file" 2>&1)" && rc=0 || rc=$?
  rm -f "$file"
  case "$rc" in
  0) return 0 ;;
  1)
    while IFS= read -r line; do
      printf 'line %s\n' "${line#"$file":}"
    done <<<"$out"
    return 1
    ;;
  *)
    printf '%s\n' "$out" >&2
    return 2
    ;;
  esac
}

# Check the sudoers fragment TEXT an installer is about to install, as the
# developer, before any root step: scripts/check_sudoers_dropins.py (CHECKER)
# must accept it (it accepts exactly the shapes the installers generate, so
# nothing spliced in from a path or the environment can add a rule; REPO_ROOT
# is the checkout no rule may point into), and `visudo -cf` must parse it.
# Root parses the installed copy again before it is renamed into place
# (ah_install_sudoers_drop_in). Prints the fragment and the reasons, and
# fails, otherwise.
ah_check_drop_in_text() {
  local checker="$1" repo_root="$2" text="$3" problems rc check
  problems="$(ah_drop_in_problems "$checker" "$text" "$repo_root")" && rc=0 || rc=$?
  if [ "$rc" -ne 0 ]; then
    if [ "$rc" -eq 1 ]; then
      echo "ERROR: $checker refuses the generated sudoers fragment; nothing was installed:" >&2
      printf '%s\n' "$problems" | sed 's/^/  /' >&2
    else
      echo "ERROR: could not check the generated sudoers fragment with $checker; nothing was installed." >&2
    fi
    echo "Contents:" >&2
    printf '%s\n' "$text" >&2
    return 1
  fi
  check="$(mktemp)" || return 1
  printf '%s\n' "$text" >"$check"
  if ! visudo -cf "$check" >/dev/null; then
    echo "ERROR: generated sudoers fragment failed visudo validation. Contents:" >&2
    cat "$check" >&2
    rm -f "$check"
    return 1
  fi
  rm -f "$check"
}

# Print the names of the entries directly in DIR that start with PREFIX, as
# "./<name>" followed by a NUL byte, as root (/etc/sudoers.d is readable by
# root alone on many hosts). Prints nothing when DIR does not exist; fails
# when it cannot list it.
ah_root_list_names() {
  local dir="$1" prefix="$2"
  # shellcheck disable=SC2016 # expanded by root's shell
  ah_sudo sh -c 'if [ -d "$1" ]; then cd "$1" && find . -mindepth 1 -maxdepth 1 -name "$2*" -print0; fi' sh "$dir" "$prefix"
}

# Print, one per line, the workspace identifiers of the entries in DIR named
# PREFIX<identifier> (see ah_root_list_names). A name whose remainder is not a
# workspace identifier (ah_sudoers_word_ok) is reported on stderr and makes
# the function fail after printing the rest; so does a failed listing. The
# listing is read as it arrives, NUL-separated, and ends with a record saying
# whether root could list DIR, so no temporary file is needed.
ah_root_list_workspace_ids() {
  local dir="$1" prefix="$2" record name id rc=0 complete=""
  {
    if ah_root_list_names "$dir" "$prefix"; then
      printf 'listed\0'
    else
      printf 'failed\0'
    fi
  } | {
    while IFS= read -r -d '' record; do
      case "$record" in
      ./*)
        name="${record#./}"
        id="${name#"$prefix"}"
        if ah_sudoers_word_ok "$id"; then
          printf '%s\n' "$id"
        else
          printf 'WARNING: %s/%q does not end in a workspace identifier; remove it by hand after checking it.\n' "$dir" "$name" >&2
          rc=1
        fi
        ;;
      listed) complete=1 ;;
      *) ;;
      esac
    done
    if [ -z "$complete" ]; then
      echo "ERROR: could not list $dir." >&2
      rc=1
    fi
    exit "$rc"
  }
}

# Remove every drop-in in AH_SUDOERS_DIR named DROP_PREFIX<id> and every
# install directory in AH_ROOT_INSTALL_PREFIX named DIR_PREFIX<id>, whatever
# worktree they were made for, each pair with ah_uninstall_root_owned (the
# same ownership checks), and list what was removed. For `disable --all`,
# which needs no daemon build. Fails when a directory cannot be listed, a name
# is not of that form, or a removal fails; removes what it can first.
ah_uninstall_all_root_owned() {
  local drop_prefix="$1" dir_prefix="$2" ids id rc=0
  ids="$({
    ah_root_list_workspace_ids "$AH_SUDOERS_DIR" "$drop_prefix" || echo "!"
    ah_root_list_workspace_ids "$AH_ROOT_INSTALL_PREFIX" "$dir_prefix" || echo "!"
  } | LC_ALL=C sort -u)"
  if [ -z "$ids" ]; then
    echo "Nothing to remove: no $AH_SUDOERS_DIR/$drop_prefix* drop-in and no $AH_ROOT_INSTALL_PREFIX/$dir_prefix* directory."
    return 0
  fi
  while IFS= read -r id; do
    if [ "$id" = "!" ]; then
      rc=1
      continue
    fi
    ah_uninstall_root_owned "$AH_SUDOERS_DIR/$drop_prefix$id" "$AH_ROOT_INSTALL_PREFIX/$dir_prefix$id" || rc=1
  done <<<"$ids"
  return "$rc"
}

# Warn about every drop-in of the kinds in AH_MANAGED_DROP_INS on this host,
# for any worktree, that scripts/check_sudoers_dropins.py (CHECKER) refuses.
# Earlier versions of the installers wrote drop-ins that name scripts in a
# checkout, keep environment variables, or grant tracers and file readers with
# open arguments. Each such drop-in gives every process running as its user
# passwordless root, and replacing or removing one worktree's drop-in leaves
# the others in place. Prints, for each, the checker's reasons and the command
# that removes it. A warning is not a failure: fails only when it could not
# look, and says so.
ah_warn_stale_drop_ins() {
  local checker="$1" kind drop_prefix dir_prefix remove ids id path text problems check_rc rc=0
  for kind in "${AH_MANAGED_DROP_INS[@]}"; do
    IFS='|' read -r drop_prefix dir_prefix remove <<<"$kind"
    ids="$(ah_root_list_workspace_ids "$AH_SUDOERS_DIR" "$drop_prefix")" || rc=1
    [ -n "$ids" ] || continue
    while IFS= read -r id; do
      path="$AH_SUDOERS_DIR/$drop_prefix$id"
      if ! text="$(ah_sudo cat -- "$path")"; then
        echo "WARNING: could not read $path to check it." >&2
        rc=1
        continue
      fi
      problems="$(ah_drop_in_problems "$checker" "$text")" && check_rc=0 || check_rc=$?
      case "$check_rc" in
      0) continue ;;
      1) ;;
      *)
        echo "WARNING: could not check $path." >&2
        rc=1
        continue
        ;;
      esac
      echo
      echo "WARNING: $path is not a drop-in this version of the installers generates."
      echo "         An earlier version wrote it, and it may still give every process running"
      echo "         as its user passwordless root. Refused lines:"
      printf '%s\n' "$problems" | sed 's/^/           /'
      echo "         Remove it with: $remove $id"
      echo "         (or every drop-in of its kind with: $remove --all)"
    done <<<"$ids"
  done
  if [ "$rc" -ne 0 ]; then
    echo "WARNING: could not check every drop-in in $AH_SUDOERS_DIR (above); look for $AH_SUDOERS_DIR/ah-* files that name scripts in a checkout." >&2
  fi
  return "$rc"
}

# Directories sudo itself is taken from, in order: NixOS's setuid wrapper
# first, then the system's. Never the caller's PATH: in a dev shell that starts
# with directories the developer can write (the checkout's dev-bin,
# node_modules/.bin), and a `sudo` planted there would be handed the
# developer's password.
AH_SUDO_CANDIDATE_DIRS="/run/wrappers/bin /usr/bin /bin"
# The sudo ah_sudo runs; empty means "resolve with ah_resolve_sudo". Never
# taken from the environment (tests set it after sourcing this file).
AH_SUDO_BIN=""

# Print the absolute path of the first `sudo` in AH_SUDO_CANDIDATE_DIRS that
# passes ah_root_owned_file_ok. Fails, with a message, when there is none.
ah_resolve_sudo() {
  local dir IFS=' '
  for dir in $AH_SUDO_CANDIDATE_DIRS; do
    [ -x "$dir/sudo" ] || continue
    if ah_root_owned_file_ok "$dir/sudo"; then
      printf '%s\n' "$dir/sudo"
      return 0
    fi
  done
  echo "ERROR: no root-owned sudo in $AH_SUDO_CANDIDATE_DIRS." >&2
  return 1
}

# Print the sudo to run: AH_SUDO_BIN when set (by code that sourced this
# file), else the test stand-in AH_TEST_SUDO_STUB when it passes
# ah_test_sudo_stub_ok, else ah_resolve_sudo. A stand-in that is set but
# refused is an error, never a fall-back to the real sudo, so a test whose
# seam breaks fails loudly instead of reaching the real sudo.
ah_sudo_command() {
  if [ -n "$AH_SUDO_BIN" ]; then
    printf '%s\n' "$AH_SUDO_BIN"
  elif [ -n "${AH_TEST_SUDO_STUB:-}" ]; then
    if ! ah_test_sudo_stub_ok; then
      echo "ERROR: refusing AH_TEST_SUDO_STUB=$AH_TEST_SUDO_STUB (see ah_test_sudo_stub_ok); not falling back to the real sudo." >&2
      return 1
    fi
    printf '%s\n' "$AH_TEST_SUDO_STUB"
  else
    ah_resolve_sudo
  fi
}

# The test seam for scripts that tests run as separate processes (the daemon
# start script): AH_TEST_SUDO_STUB names a recording sudo stand-in inside the
# test's own temporary directory AH_TEST_TMP_ROOT. Accepted only when:
#   - we are not root (as root, under the agent-iteration drop-in, sudo's
#     env_reset drops the caller's environment anyway, and root never takes a
#     command from it);
#   - AH_TEST_TMP_ROOT is an absolute, real (non-symlink) directory we own;
#   - the stand-in is an executable regular file, not a symlink, that we own,
#     at a path inside AH_TEST_TMP_ROOT without `.` or `..` segments.
# Why an environment variable is safe here: it only ever changes which
# program an *unprivileged* run hands its sudo steps to, and whoever can set
# that run's environment already controls it completely (BASH_ENV, PATH,
# LD_PRELOAD): no process gains anything it did not already have. It can
# never make a root run use another sudo.
ah_test_sudo_stub_ok() {
  local stub="${AH_TEST_SUDO_STUB:-}" root="${AH_TEST_TMP_ROOT:-}"
  [ "$(id -u)" != "0" ] || return 1
  case "$root" in
  /*) ;;
  *) return 1 ;;
  esac
  case "$stub/" in
  "${root%/}"/*/) ;;
  *) return 1 ;;
  esac
  case "$stub/" in
  */./* | */../*) return 1 ;;
  esac
  [ -d "$root" ] && [ ! -L "$root" ] && [ -O "$root" ] || return 1
  [ -f "$stub" ] && [ ! -L "$stub" ] && [ -x "$stub" ] && [ -O "$stub" ]
}

# Run COMMAND [ARG...] as the developer when we are root on their behalf
# (REAL_UID/REAL_GID as the daemon scripts' identity normalization sets them,
# else SUDO_UID/SUDO_GID, which sudo sets), else as is. Root uses this for
# every step on a path the developer can write or redirect (their runtime and
# log directories, the socket next to them): as the developer, a planted
# symlink or FIFO can only lead where the developer could go anyway. Fails
# when it cannot drop privileges, rather than running the step as root.
ah_run_as_real_user() {
  local uid="${REAL_UID:-${SUDO_UID:-}}" gid="${REAL_GID:-${SUDO_GID:-}}"
  if [ "$(id -u)" != "0" ] || [ -z "$uid" ] || [ "$uid" = "0" ]; then
    "$@"
    return
  fi
  if [ -z "$gid" ] || [ "$gid" = "0" ]; then
    gid="$(id -g "$uid" 2>/dev/null)" || return 1
  fi
  if command -v setpriv >/dev/null 2>&1; then
    setpriv --reuid="$uid" --regid="$gid" --clear-groups -- "$@"
  else
    sudo -n -u "#$uid" -g "#$gid" -- "$@"
  fi
}

# Where root keeps its own state for the root-owned copies of a worktree's
# daemon scripts (the launch records stop-ah-fs-snapshots-daemon.sh trusts):
# a directory under /run that only root can create or write, and that no
# other component owns: not /run/agent-harbor, which is the enrollment
# daemon's systemd RuntimeDirectory (owned by its service user and removed
# when it stops; specs/FS-Snapshots/FS-Snapshots-Overview.md), and not
# /run/agentharborfsd, the system daemon's socket directory. The developer's
# runtime directory, where the socket is, is never used for that: anything
# root reads there the developer chose, and anything root writes there by
# name follows whatever the developer planted at that name.
case "${OSTYPE:-}" in
darwin*) AH_ROOT_STATE_PREFIX="/private/var/run/agentharborfsd-iteration" ;;
*) AH_ROOT_STATE_PREFIX="/run/agentharborfsd-iteration" ;;
esac

# Print the root state directory of workspace ID (see AH_ROOT_STATE_PREFIX).
# Fails for an ID that is not a plain word.
ah_root_state_dir_for_workspace() {
  ah_sudoers_word_ok "$1" || return 1
  printf '%s\n' "$AH_ROOT_STATE_PREFIX/$1"
}

# As root, create DIR and its parent when missing (root:root, 0755: the
# developer may read the records, as their own stop script does, but never
# change them) and check them, the parent before anything is created in it:
# real directories, not symlinks, the physical path equal to the one given,
# and everything up to / root-owned and writable by root alone
# (ah_root_owned_dir_chain_ok). A pre-existing parent another user owns (a
# service's RuntimeDirectory, say) is refused. Fails, with a message,
# otherwise and when not root.
ah_prepare_root_state_dir() {
  local dir="$1" level
  if [ "$(id -u)" != "0" ]; then
    echo "ERROR: only root prepares the root state directory $dir." >&2
    return 1
  fi
  case "$dir" in
  /*/*) ;;
  *)
    echo "ERROR: $dir is not an absolute path below a parent directory." >&2
    return 1
    ;;
  esac
  for level in "${dir%/*}" "$dir"; do
    # mkdir never follows a symlink at the name it creates: it fails instead.
    if [ ! -L "$level" ] && [ ! -e "$level" ]; then
      (umask 022 && mkdir -m 0755 -- "$level") 2>/dev/null || true
    fi
    if [ -L "$level" ] || [ ! -d "$level" ]; then
      echo "ERROR: $level is not a directory (or is a symlink); refusing to keep root's state there." >&2
      return 1
    fi
    if [ "$(cd -P -- "$level" 2>/dev/null && pwd -P)" != "$level" ] || ! ah_root_owned_dir_chain_ok "$level"; then
      echo "ERROR: $level or a directory above it is not a root-owned directory only root can write; refusing to keep root's state there." >&2
      return 1
    fi
  done
}

# ---------------------------------------------------------------------------
# Installing a sudoers drop-in and the root-owned copies it names.
#
# These run as the developer and escalate each step with ah_sudo (sudo asks
# for the password once). Root never reads a file by a path the developer
# controls: the developer reads each source and streams it to root, and root
# writes only inside directories it has just created. A staged file that the
# developer's other processes could swap for a symlink is never handed to root.
# ---------------------------------------------------------------------------

# Run COMMAND [ARG...] as root on the fixed root PATH. sudo itself is run by
# its absolute, root-owned path (ah_sudo_command); it starts /bin/sh by its
# absolute path, and that shell sets PATH to ah_root_path before it looks
# COMMAND up. Where sudoers sets no secure_path (macOS, some distributions),
# a bare `sudo sh` or `sudo install` is looked up on the caller's PATH, and in
# a dev shell that starts with directories the developer can write (the
# checkout's dev-bin, node_modules/.bin): whatever another process put there
# would run as root.
ah_sudo() {
  local root_path sudo_bin
  root_path="$(ah_root_path)"
  if [ -z "$root_path" ]; then
    echo "ERROR: found no root-owned tool directory for a root step." >&2
    return 1
  fi
  sudo_bin="$(ah_sudo_command)" || return 1
  # shellcheck disable=SC2016 # expanded by that shell
  "$sudo_bin" -- /bin/sh -c 'PATH=$1; export PATH; shift; exec "$@"' sh "$root_path" "$@"
}

# Write stdin to the root-owned file DEST with MODE (octal).
ah_root_write() {
  local dest="$1" mode="$2"
  # shellcheck disable=SC2016 # expanded by root's shell
  ah_sudo sh -c 'umask 077 && cat >"$1" && chmod "$2" "$1"' sh "$dest" "$mode"
}

# Install the sudoers fragment TEXT as DROP_IN (/etc/sudoers.d/<name>). Root
# writes it under a name `@includedir` skips (it starts with a dot), checks it
# with visudo, and renames it into place, so sudo never reads a half-written
# or invalid rule.
ah_install_sudoers_drop_in() {
  local drop_in="$1" text="$2"
  local tmp="${drop_in%/*}/.${drop_in##*/}.new"
  ah_sudo install -d -m 0750 -o root -g root "${drop_in%/*}"
  printf '%s\n' "$text" | ah_root_write "$tmp" 0440
  if ! ah_sudo visudo -cf "$tmp" >/dev/null; then
    ah_sudo rm -f -- "$tmp"
    echo "ERROR: the sudoers fragment for $drop_in failed visudo validation." >&2
    return 1
  fi
  ah_sudo mv -f -- "$tmp" "$drop_in"
}

# Remove DROP_IN, then INSTALL_DIR (which must sit directly under
# AH_ROOT_INSTALL_PREFIX and be a real, root-owned directory), then the prefix
# when nothing else is left in it. The rule goes first so it never names a
# half-removed copy.
ah_uninstall_root_owned() {
  local drop_in="$1" install_dir="$2"
  case "$install_dir" in
  "$AH_ROOT_INSTALL_PREFIX"/*/* | "$AH_ROOT_INSTALL_PREFIX"/) return 1 ;;
  "$AH_ROOT_INSTALL_PREFIX"/?*) ;;
  *) return 1 ;;
  esac
  if ah_sudo test -e "$drop_in"; then
    ah_sudo rm -f -- "$drop_in"
    echo "Removed: $drop_in"
  else
    echo "Nothing to remove at $drop_in"
  fi
  if ah_sudo test -L "$install_dir"; then
    echo "ERROR: $install_dir is a symlink; remove it by hand after checking it." >&2
    return 1
  fi
  if ah_sudo test -d "$install_dir"; then
    if ! ah_root_owned_dir_chain_ok "$install_dir"; then
      echo "ERROR: $install_dir is not root-owned; remove it by hand after checking it." >&2
      return 1
    fi
    ah_sudo rm -rf --one-file-system -- "$install_dir"
    echo "Removed: $install_dir"
  fi
  if ah_sudo test -d "$AH_ROOT_INSTALL_PREFIX"; then
    ah_sudo rmdir -- "$AH_ROOT_INSTALL_PREFIX" 2>/dev/null || true
  fi
}

# Create INSTALL_DIR afresh (root:root) and fill it. Each further argument is
# "<relative destination>|<mode>|<source file>", or "<relative destination>|
# <mode>|var:<NAME>" for generated content held in the shell variable NAME
# (written with a trailing newline). Content hashes are taken by root
# from the installed copies and must equal what the developer read; they are
# kept in INSTALL_DIR/SHA256SUMS. On a mismatch everything is removed again.
ah_install_root_owned_tree() {
  local install_dir="$1"
  shift
  ah_sudo mkdir -p -- "$AH_ROOT_INSTALL_PREFIX"
  if ! ah_root_owned_dir_chain_ok "$AH_ROOT_INSTALL_PREFIX"; then
    echo "ERROR: $AH_ROOT_INSTALL_PREFIX or a directory above it is not root-owned or is writable by others." >&2
    return 1
  fi
  ah_sudo mkdir -m 0700 -- "$install_dir"

  local spec dest mode src sum expected="" text_var
  for spec in "$@"; do
    dest="${spec%%|*}"
    mode="${spec#*|}"
    src="${mode#*|}"
    mode="${mode%%|*}"
    ah_sudo mkdir -p -- "$install_dir/$(dirname "$dest")"
    if [[ "$src" == var:* ]]; then
      text_var="${src#var:}"
      sum="$(printf '%s\n' "${!text_var}" | sha256sum)"
      printf '%s\n' "${!text_var}" | ah_root_write "$install_dir/$dest" "$mode"
    else
      sum="$(sha256sum <"$src")"
      ah_root_write "$install_dir/$dest" "$mode" <"$src"
    fi
    expected+="${sum%% *}  ./$dest"$'\n'
  done

  local installed
  # shellcheck disable=SC2016 # expanded by root's shell
  installed="$(ah_sudo sh -c 'cd "$1" && find . -type f -print0 | LC_ALL=C sort -z | xargs -0 sha256sum' sh "$install_dir")"
  if [ "$installed" != "$(printf '%s' "$expected" | LC_ALL=C sort -k2)" ]; then
    echo "ERROR: the copies installed in $install_dir do not match their sources; removing them." >&2
    ah_sudo rm -rf --one-file-system -- "$install_dir"
    return 1
  fi
  printf '%s\n' "$installed" | ah_root_write "$install_dir/SHA256SUMS" 0444
  ah_sudo find "$install_dir" -type d -exec chmod 0755 {} +
}

# Report whether sudo loads DROP_IN and applies NOPASSWD to COMMAND. A naive
# `sudo -nl <cmd>` check is fooled by broad rules like `(ALL : ALL) SETENV:
# ALL` (which permit the command but still require a password); this confirms
# the drop-in appears as a rule source and that its options include
# `!authenticate`. Prints the NixOS hint and fails otherwise.
ah_report_drop_in_loaded() {
  local drop_in="$1" command="$2" rules sudo_bin
  sudo_bin="$(ah_sudo_command)" || return 1
  rules="$("$sudo_bin" -nll 2>/dev/null || true)"
  if printf '%s\n' "$rules" | grep -qF "Sudoers entry: $drop_in" &&
    printf '%s\n' "$rules" | awk -v p="$command" '
            index($0, "Sudoers entry: ") == 1 { next }
            /Options:.*!authenticate/ { auth_off=1 }
            index($0, p) { in_block=1 }
            END { exit !(auth_off && in_block) }
         '; then
    echo "Verified: drop-in is loaded by sudo and NOPASSWD applies."
    return 0
  fi
  echo "WARNING: drop-in installed but NOT picked up by sudo on this host."
  echo
  echo "  This usually means /etc/sudoers does not contain"
  echo "      @includedir /etc/sudoers.d"
  echo "  (or the older spelling \`#includedir\`).  On NixOS the file is"
  echo "  generated from configuration.nix, so add this to your config:"
  echo
  echo "      security.sudo.extraConfig = ''"
  echo "        @includedir /etc/sudoers.d"
  echo "      '';"
  echo
  echo "  …then \`sudo nixos-rebuild switch\` and re-run this target."
  echo "  Inspect live rules with: sudo -ll"
  return 1
}
