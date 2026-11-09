# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
# shellcheck shell=bash
#
# Who holds what under a cargo-target path: the live-process detector shared by
# the two sweeps that delete inside the shared cargo-target root.
#
# Source this file (`. scripts/lib/cargo-target-holders.sh`) to get:
#
#   ah_holders_unavailable          print why holders cannot be seen here, or
#                                   nothing (and return 1) when they can
#   ah_refuse_off_linux NAME UNIT WHAT
#                                   on any host but Linux, say NAME is Linux
#                                   only and what to run instead, and return
#                                   AH_EXIT_NO_PROC_HOST (78)
#   ah_no_proc_alternatives         list the sweeps that need no /proc
#   ah_holder_scan PREFIX...        list every live process path under PREFIX
#   ah_mount_points_under PREFIX... list mount points under PREFIX
#   ah_flock_is_held FILE           true when someone holds an flock on FILE
#
# Consumers:
#
#   * scripts/sweep-cargo-target-lru.sh     maps each path to the whole target
#                                           dir it lies in (CTL-M1);
#   * scripts/prune-cargo-target-units.sh   maps each path to the Cargo unit
#                                           it belongs to, inside one target
#                                           dir (CTL-M2).
#
# The rules, and the measurements behind them, are in
# docs/contributors/Cargo-Target-Disk-Policy.md § 6 and
# specs/Cargo-Target-Lifetime.md CTL-AREQ3. In short: a path is held when, for
# some live process other than the caller and its own children, its cwd, exe,
# an open fd or a mapped file is that path; or CARGO_TARGET_DIR or
# CARGO_BUILD_TARGET_DIR in its environment names it; or its argv names it.
#
# Fail toward keeping, with one measured refinement. Of 992 processes on the
# host this was written on, 809 had a /proc this user cannot read: every other
# user's and root's, plus 9 of this user's own that are non-dumpable
# (sshd-session, systemd --user, a keyring daemon, and an
# `agentharborfs-fuse-host` run FROM the root with a file capability). Treating
# every unreadable process as "holds everything" would make every sweep a no-op
# on a multi-user host. So an unreadable process is judged by its argv, which
# /proc keeps world-readable and which names the binary it was run from -- that
# is what catches the fuse host above. Only an unreadable process whose argv is
# ALSO empty, that is neither a zombie nor a kernel thread, and that is still
# so half a second later (a process passing through exit or exec shows an empty
# argv for an instant) holds everything: zero such processes existed on that
# host.
#
# No `< <(...)` anywhere in here. Bash 5.3 (measured on p3, p9 and p15)
# corrupts its heap and aborts, about one run in ten, when a `while read` loop
# fed by a process substitution runs external commands while the substituted
# process is still alive. Command substitutions into here-strings do not.

# Print why live holders cannot be established on this host, and return 0; or
# print nothing and return 1 when they can.
#
#   * Without /proc (macOS) nothing can be proved unheld.
#   * Inside a PID namespace (a container, `unshare -p`, a bubblewrap sandbox)
#     /proc lists only that namespace's processes, so every build outside it
#     would look unheld. 4026531836 is PROC_PID_INIT_INO, the fixed inode of
#     the initial PID namespace (include/linux/proc_ns.h).
ah_holders_unavailable() {
  if [[ "$(uname -s)" != Linux ]] || [[ ! -r /proc/self/stat ]]; then
    echo "no /proc on this host, so nothing can be proved unheld"
    return 0
  fi
  if [[ "$(stat -L -c %i /proc/self/ns/pid 2>/dev/null)" != 4026531836 ]]; then
    echo "not in the host's PID namespace, so processes outside it cannot be seen"
    return 0
  fi
  return 1
}

# The exit status of a sweep that refuses a host without /proc: EX_CONFIG
# (sysexits(3)), this repo's "the host cannot supply what this run needs".
# Non-zero on purpose, so a caller that asked for space to be reclaimed learns
# that it was not, instead of seeing a quiet success.
AH_EXIT_NO_PROC_HOST=78

# Print what reclaims Cargo target space on a host without /proc (macOS), in
# the order to try them. None of these reads /proc;
# docs/contributors/Cargo-Target-Disk-Policy.md says what each one removes.
ah_no_proc_alternatives() {
  cat <<'ALTERNATIVES'
On macOS, reclaim space with the tools that need no /proc, in this order
(docs/contributors/Cargo-Target-Disk-Policy.md):
  just reap-orphan-test-binaries              # strays first; reports only
  just sweep-cargo-deps                       # reports; then --apply
  just sweep-cargo-target --free-floor-gb=N   # incremental sessions
  just free-disk-space                        # last resort: this checkout only
ALTERNATIVES
}

# On Linux, return 0 and print nothing. On any other host, print on stderr
# that NAME is Linux only, that no UNIT can be proved unheld there, that WHAT
# did not happen, and the alternatives; then return AH_EXIT_NO_PROC_HOST, which
# the caller exits with. Call it before the script locates, creates or launches
# anything. A Linux host whose /proc is unreadable or namespaced is not refused
# here: ah_holders_unavailable reports it, and the caller decides.
ah_refuse_off_linux() {
  local name="$1" unit="$2" what="$3" kernel
  kernel="$(uname -s 2>/dev/null)" || kernel=""
  [[ "$kernel" == Linux ]] && return 0
  {
    echo "$name: Linux only. This host is ${kernel:-unknown}, which has no /proc,"
    echo "so no $unit can be proved unheld (specs/Cargo-Target-Lifetime.md, \"Out of scope\")."
    echo "$what"
    ah_no_proc_alternatives
  } >&2
  return "$AH_EXIT_NO_PROC_HOST"
}

# True when PID is the calling script ($$, which a sourced function and every
# subshell of it share) or one of its descendants. A process that has exited
# is reported as ours too: it holds nothing any more.
ah_holder_is_ours() {
  local pid="$1" stat rest ppid depth=0
  while ((depth++ < 64)); do
    [[ "$pid" == "$$" ]] && return 0
    ((pid > 1)) || return 1
    read -r stat 2>/dev/null <"/proc/$pid/stat" || return 0
    rest="${stat##*) }"
    read -r _ ppid _ <<<"$rest"
    pid="$ppid"
  done
  return 1
}

# Emit one record for PATH if it lies under one of the prefixes: the path is
# cut so that it starts at the first prefix found in it (a maps line carries
# the address range first). Records are `<pid>\t<how>\t<path>`.
_ah_holder_emit() {
  local pid="$1" how="$2" path="$3" prefix
  shift 3
  for prefix in "$@"; do
    [[ "$path" == *"$prefix"* ]] || continue
    ah_holder_is_ours "$pid" && return 0
    printf '%s\t%s\t%s%s\n' "$pid" "$how" "$prefix" "${path#*"$prefix"}"
    return 0
  done
  return 0
}

# Print one line per live process path under any PREFIX (each an absolute
# directory spelling ending in `/`; pass the path both as spelled and
# canonicalised, since processes name it either way):
#
#   <pid> TAB <how> TAB <path>
#
# <how> is cwd, exe, fd, mmap, env or argv. A link to a deleted file reads
# "<path> (deleted)"; env and argv paths get a trailing `/` so that a value
# naming PREFIX's subdirectory itself still matches it. When some process may
# hold everything (unreadable and argv empty, see the header), the line
# `ALL TAB <description>` is printed as well. The caller's own process tree is
# never reported.
ah_holder_scan() {
  local p pid line path how args a stat rest state flags prefix
  local finds=()
  for prefix in "$@"; do
    finds+=(-o -lname "$prefix*")
  done
  # Links: cwd, exe, and every fd. One `find` over all of /proc rather than a
  # readlink per entry; unreadable entries are skipped silently and handled
  # by the argv rule below.
  while IFS=' ' read -r path line; do
    [[ -n "$path" ]] || continue
    pid="${path#/proc/}"
    pid="${pid%%/*}"
    case "$path" in
    */cwd) how=cwd ;;
    */exe) how=exe ;;
    *) how=fd ;;
    esac
    _ah_holder_emit "$pid" "$how" "$line" "$@"
  done <<<"$(find /proc/[0-9]*/cwd /proc/[0-9]*/exe /proc/[0-9]*/fd/ -maxdepth 1 \
    \( -false "${finds[@]}" \) -printf '%p %l\n' 2>/dev/null)"

  # Mapped files, including ones whose fd has been closed.
  local greps=()
  for prefix in "$@"; do
    greps+=(-e "$prefix")
  done
  while IFS= read -r line; do
    [[ -n "$line" ]] || continue
    pid="${line#/proc/}"
    pid="${pid%%/*}"
    _ah_holder_emit "$pid" mmap "${line#*:}" "$@"
  done <<<"$(grep -F -H "${greps[@]}" /proc/[0-9]*/maps 2>/dev/null)"

  # CARGO_TARGET_DIR / CARGO_BUILD_TARGET_DIR in the environment.
  # NUL-separated, turned into lines: a here-string cannot carry NULs, and a
  # target dir path with a newline in it is not one Cargo would accept anyway.
  while IFS= read -r line; do
    [[ "$line" == /proc/* ]] || continue
    pid="${line#/proc/}"
    pid="${pid%%/*}"
    _ah_holder_emit "$pid" env "${line#*=}/" "$@"
  done <<<"$(grep -a -z -H -E '^CARGO(_BUILD)?_TARGET_DIR=' /proc/[0-9]*/environ 2>/dev/null | tr '\0' '\n')"

  # argv, for every process -- the only signal for one whose /proc is closed.
  # One substring test over the whole argv first: a busy host has linker
  # command lines of thousands of arguments (185k arguments over 1460
  # processes measured during a parallel build), and a function call per
  # argument turned a scan from well under a second into seven.
  local suspects=() pass joined hit
  for p in /proc/[0-9]*; do
    pid="${p#/proc/}"
    args=()
    mapfile -d '' -t args 2>/dev/null <"$p/cmdline" || continue
    if ((${#args[@]} == 0)); then
      [[ ! -r "$p/environ" ]] && suspects+=("$pid")
      continue
    fi
    joined="${args[*]}"
    hit=0
    for prefix in "$@"; do
      [[ "$joined" == *"${prefix%/}"* ]] && hit=1 && break
    done
    ((hit)) || continue
    for a in "${args[@]}"; do
      [[ -n "$a" ]] && _ah_holder_emit "$pid" argv "$a/" "$@"
    done
  done

  # An unreadable process with an empty argv holds everything -- unless it is
  # a zombie, a kernel thread, or merely passing through exit or exec, where
  # the argv is empty for an instant. Measured: two such transients in one
  # test run on a busy host, gone a moment later. So look again after a pause.
  for pass in 1 2; do
    ((${#suspects[@]})) || break
    ((pass == 1)) || sleep 0.5
    local still=()
    for pid in "${suspects[@]}"; do
      p="/proc/$pid"
      read -r stat 2>/dev/null <"$p/stat" || continue
      rest="${stat##*) }"
      read -r state _ _ _ _ _ flags _ <<<"$rest"
      [[ "$state" == [ZX] ]] && continue
      (((flags & 0x00200000) != 0)) && continue # PF_KTHREAD
      args=()
      mapfile -d '' -t args 2>/dev/null <"$p/cmdline" || continue
      if ((${#args[@]})); then
        for a in "${args[@]}"; do
          [[ -n "$a" ]] && _ah_holder_emit "$pid" argv "$a/" "$@"
        done
        continue
      fi
      ah_holder_is_ours "$pid" && continue
      still+=("$pid")
    done
    suspects=("${still[@]:-}")
    [[ -n "${suspects[0]:-}" ]] || suspects=()
  done
  if ((${#suspects[@]})); then
    pid="${suspects[0]}"
    printf 'ALL\tpid %s (%s): /proc unreadable and argv empty\n' "$pid" "$(cat "/proc/$pid/comm" 2>/dev/null || echo '?')"
  fi
  return 0
}

# Print every mount point under any PREFIX (spelled as for ah_holder_scan),
# one per line, with a trailing `/`. Removing a directory with a mount point
# below it would recurse into the mounted filesystem -- a leftover FUSE or bind
# mount from a test -- and delete what it exposes, which can be anything on
# the host. Mount points are field 5 of mountinfo, octal-escaped
# (proc_pid_mountinfo(5)).
ah_mount_points_under() {
  local mp prefix
  while IFS= read -r mp; do
    [[ -n "$mp" ]] || continue
    for prefix in "$@"; do
      if [[ "$mp/" == "$prefix"?* ]]; then
        printf '%s/\n' "$mp"
        break
      fi
    done
  done <<<"$(awk '{ print $5 }' /proc/self/mountinfo 2>/dev/null |
    sed -e 's/\\040/ /g' -e 's/\\011/\t/g' -e 's/\\134/\\/g')"
  return 0
}

# True when someone holds an flock on FILE, the way a running cargo holds a
# `.cargo-lock`: a non-blocking exclusive flock fails. The probe's own lock is
# released as soon as `true` exits.
ah_flock_is_held() {
  ! flock -n -x "$1" true 2>/dev/null
}
