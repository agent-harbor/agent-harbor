# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
# shellcheck shell=bash
#
# Who holds what under a cargo-target path: the live-process detector shared by
# the two sweeps that delete inside the shared cargo-target root.
#
# Source this file (`. scripts/lib/cargo-target-holders.sh`) to get:
#
#   ah_holder_backend               print how holders are read here: proc,
#                                   lsof, or none
#   ah_holders_unavailable          print why holders cannot be seen here, or
#                                   nothing (and return 1) when they can
#   ah_refuse_unsupported_host NAME UNIT WHAT
#                                   on a host where no backend works, say that
#                                   no UNIT can be proved unheld there, that
#                                   WHAT did not happen and what to run
#                                   instead, and return
#                                   AH_EXIT_HOLDERS_UNSUPPORTED (78)
#   ah_no_proc_alternatives         list the sweeps that need no holder scan
#   ah_holder_scan PREFIX...        list every live process path under PREFIX
#   ah_holder_comm PID              the process's name, for messages
#   ah_process_start_identity PID   the process's start time, to tell it
#                                   from a later process with the same pid
#   ah_process_cwds                 list every live process's cwd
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
# TWO BACKENDS (specs/Cargo-Target-Lifetime.md CTL-AREQ8)
# -------------------------------------------------------
#   proc  Linux. Everything is read from /proc, as described below.
#   lsof  macOS, which has no /proc. cwd, exe, open fds and mapped files come
#         from one `lsof -n -P -w -F pfn` over every process (fd `cwd`/`rtd`
#         -> cwd, `txt` -> exe, `mem`/`DEL` -> mmap, anything else -> fd);
#         CARGO_TARGET_DIR and CARGO_BUILD_TARGET_DIR from `ps axeww`; argv
#         from `ps axww -o args=`; the caller's own process tree from
#         `ps -o ppid=`; mount points from mount(8) (or /proc/self/mountinfo
#         where there is one); names from `ps -o comm=`.
# The backend is chosen by the kernel (uname -s: Linux -> proc, Darwin ->
# lsof), or by AH_CARGO_TARGET_HOLDERS=proc|lsof, which is how the tests run
# the lsof backend on Linux with the real lsof and ps. Any other host, or a
# Darwin host without lsof and ps, has no backend: the sweeps refuse there.
#
# The lsof backend has no "holds everything" verdict. lsof cannot read another
# user's processes either, and those are judged by their argv exactly as with
# /proc; but ps shows every process's argv on both systems, so the empty-argv
# case the /proc backend guards against does not arise in the same form. What
# it does guard against is a listing it cannot trust: lsof or ps exiting with
# any status but 0 (or timing out), a listing without the caller's own
# process, or an environment listing that shows no environment even for the
# caller. Each holds everything, and the deleting scripts then keep every dir
# and exit non-zero, so a scheduled run that could not look is not mistaken
# for one that found nothing to do.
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
# process is still alive.
#
# And no here-string (`<<<`) either: a loop walks a listing with
# ah_split_lines, which does no I/O. Since 5.1, bash feeds a here-string or
# here-document of up to its compile-time pipe size (64 KiB on macOS; measured
# with 5.3p9: 65536 bytes went through a pipe, 65537 through a temp file) by
# creating a pipe, writing the whole text into it and only then reading it --
# in ONE process, the only reader being the writer itself. That is safe only
# while the kernel takes the whole text without blocking. A macOS pipe starts
# with a 16 KiB buffer and grows to 64 KiB only while the kernel's pipe memory
# allows it; a Linux user past fs.pipe-user-pages-soft gets pipes of one page
# (two since Linux 5.14). When the text does not fit, the write blocks for
# ever: nothing else can drain it.
# That is how a sweep on m3 held its lock from 2026-11-15 to 2026-11-21: a
# command substitution of the holder scan (pid 638, the sweep's only child)
# sat with no children and no CPU time, holding both ends of a 16 KiB pipe
# (fds 3 and 4) and the sweep's lock fd, right after the sweep had measured
# its 123 GiB root -- the shape of `done <<<"$listing"` (an lsof or ps
# listing of that root's holders) blocked in its own write.

# ah_split_lines ARRAY TEXT: set ARRAY (a name) to the lines of TEXT, empty
# lines dropped, by word splitting on newlines with globbing off. Pure
# expansion: no pipe, no temp file, nothing that can block. A line keeps its
# spaces and tabs; every loop here skipped empty lines anyway.
ah_split_lines() {
  # The nameref's own name is private enough that no caller passes it.
  local -n _ah_split_lines_out="$1"
  local IFS=$'\n' _ah_split_lines_glob_was_on=1
  [[ $- == *f* ]] && _ah_split_lines_glob_was_on=0
  set -f
  # shellcheck disable=SC2206 # splitting on newlines is the point; globbing is off
  _ah_split_lines_out=($2)
  ((_ah_split_lines_glob_was_on)) && set +f
  return 0
}

# ah_split_words ARRAY TEXT: set ARRAY to the blank-separated words of TEXT
# (what `read -r -a ARRAY <<<"$TEXT"` gave), without a here-string.
ah_split_words() {
  local -n _ah_split_words_out="$1"
  local IFS=$' \t\n' _ah_split_words_glob_was_on=1
  [[ $- == *f* ]] && _ah_split_words_glob_was_on=0
  set -f
  # shellcheck disable=SC2206 # splitting on blanks is the point; globbing is off
  _ah_split_words_out=($2)
  ((_ah_split_words_glob_was_on)) && set +f
  return 0
}

# ah_split_record LINE: split a `<a> TAB <b> TAB <rest>` record into the
# caller's locals _rec_a, _rec_b and _rec_c, as `IFS=$'\t' read -r a b c` did:
# a missing field is empty, and the last takes the rest of the line, tabs and
# all. Declared by the caller (`local _rec_a _rec_b _rec_c`).
ah_split_record() {
  local line="$1"
  _rec_a="${line%%$'\t'*}"
  _rec_b=""
  _rec_c=""
  [[ "$line" == *$'\t'* ]] || return 0
  line="${line#*$'\t'}"
  _rec_b="${line%%$'\t'*}"
  [[ "$line" == *$'\t'* ]] || return 0
  _rec_c="${line#*$'\t'}"
  return 0
}

# The backend this host gets: proc, lsof or none. Fixed when this file is
# sourced, so that every probe of one run reads the same way.
_ah_select_holder_backend() {
  case "${AH_CARGO_TARGET_HOLDERS:-}" in
  proc | lsof)
    printf '%s\n' "$AH_CARGO_TARGET_HOLDERS"
    return 0
    ;;
  "") ;;
  *)
    # A misspelt override must not fall back to a backend nobody asked for.
    echo none
    return 0
    ;;
  esac
  case "$(uname -s 2>/dev/null)" in
  Linux) echo proc ;;
  Darwin) echo lsof ;;
  *) echo none ;;
  esac
}
_AH_HOLDER_BACKEND="$(_ah_select_holder_backend)"

ah_holder_backend() {
  printf '%s\n' "$_AH_HOLDER_BACKEND"
}

# True when the lsof backend has the two commands it reads.
_ah_lsof_tools_present() {
  command -v lsof >/dev/null 2>&1 && command -v ps >/dev/null 2>&1
}

# Print why live holders cannot be established on this host, and return 0; or
# print nothing and return 1 when they can.
#
#   * With no backend (neither Linux's /proc nor lsof) nothing can be proved
#     unheld.
#   * Inside a PID namespace (a container, `unshare -p`, a bubblewrap sandbox)
#     /proc, and lsof, which reads it, list only that namespace's processes,
#     so every build outside it would look unheld. 4026531836 is
#     PROC_PID_INIT_INO, the fixed inode of the initial PID namespace
#     (include/linux/proc_ns.h). macOS has no PID namespaces.
ah_holders_unavailable() {
  case "$_AH_HOLDER_BACKEND" in
  proc)
    if [[ ! -r /proc/self/stat ]]; then
      echo "no readable /proc on this host, so nothing can be proved unheld"
      return 0
    fi
    ;;
  lsof)
    if ! _ah_lsof_tools_present; then
      echo "lsof or ps not found, so nothing can be proved unheld"
      return 0
    fi
    ;;
  *)
    echo "neither /proc nor lsof on this host, so nothing can be proved unheld"
    return 0
    ;;
  esac
  # The /proc backend requires the check to pass; lsof makes it where there
  # is a /proc (Linux, under the override) and has nothing to check on macOS.
  if [[ "$_AH_HOLDER_BACKEND" == proc || -e /proc/self/ns/pid ]] &&
    [[ "$(stat -L -c %i /proc/self/ns/pid 2>/dev/null)" != 4026531836 ]]; then
    echo "not in the host's PID namespace, so processes outside it cannot be seen"
    return 0
  fi
  return 1
}

# The exit status of a sweep that refuses a host where no holder can be seen:
# EX_CONFIG (sysexits(3)), this repo's "the host cannot supply what this run
# needs". Non-zero on purpose, so a caller that asked for space to be reclaimed
# learns that it was not, instead of seeing a quiet success.
AH_EXIT_HOLDERS_UNSUPPORTED=78
# The exit status of a run that kept everything because it could not see the
# holders this time (a listing it cannot trust: see the lsof backend; /proc
# unreadable or namespaced; no flock(1)): EX_TEMPFAIL, so a scheduled run that
# could not look is told from one that found nothing to do.
AH_EXIT_HOLDERS_UNKNOWN=75

# Print what reclaims Cargo target space on a host where no holder can be
# seen, in the order to try them. None of these reads which process holds
# what; docs/contributors/Cargo-Target-Disk-Policy.md says what each one
# removes.
ah_no_proc_alternatives() {
  cat <<'ALTERNATIVES'
Without /proc or lsof, reclaim space with the tools that need neither, in this
order (docs/contributors/Cargo-Target-Disk-Policy.md):
  just reap-orphan-test-binaries              # strays first; reports only
  just sweep-cargo-deps                       # reports; then --apply
  just sweep-cargo-target --free-floor-gb=N   # incremental sessions
  just free-disk-space                        # last resort: this checkout only
ALTERNATIVES
}

# Where a backend can read holders, return 0 and print nothing. Elsewhere --
# a host that is neither Linux nor Darwin, a Darwin host without lsof, or an
# override naming an unknown backend -- print on stderr that no UNIT can be
# proved unheld there, that WHAT did not happen, and the alternatives; then
# return AH_EXIT_HOLDERS_UNSUPPORTED, which the caller exits with. Call it
# before the script locates, creates or launches anything. A Linux host whose
# /proc is unreadable or namespaced is not refused here: ah_holders_unavailable
# reports it, and the caller decides.
ah_refuse_unsupported_host() {
  local name="$1" unit="$2" what="$3" kernel
  case "$_AH_HOLDER_BACKEND" in
  proc) return 0 ;;
  lsof) _ah_lsof_tools_present && return 0 ;;
  esac
  kernel="$(uname -s 2>/dev/null)" || kernel=""
  {
    echo "$name: this host (${kernel:-unknown}${AH_CARGO_TARGET_HOLDERS:+, AH_CARGO_TARGET_HOLDERS=$AH_CARGO_TARGET_HOLDERS}) has neither /proc nor lsof"
    echo "and ps on PATH, so no $unit can be proved unheld (specs/Cargo-Target-Lifetime.md, \"Out of scope\")."
    echo "$what"
    ah_no_proc_alternatives
  } >&2
  return "$AH_EXIT_HOLDERS_UNSUPPORTED"
}

# True when PID is the calling script ($$, which a sourced function and every
# subshell of it share) or one of its descendants. A process that has exited
# is reported as ours too: it holds nothing any more. The lsof backend walks
# the parents with ps(1), one call per ancestor, so its answers are remembered
# for the length of one scan (_ah_ours_memo, reset by ah_holder_scan).
declare -A _ah_ours_memo=()
ah_holder_is_ours() {
  local pid="$1" first="$1" stat rest ppid depth=0 verdict=1 fields=()
  if [[ "$_AH_HOLDER_BACKEND" == lsof && -n "${_ah_ours_memo[$first]:-}" ]]; then
    return "${_ah_ours_memo[$first]}"
  fi
  while ((depth++ < 64)); do
    if [[ "$pid" == "$$" ]]; then
      verdict=0
      break
    fi
    ((pid > 1)) || break
    if [[ "$_AH_HOLDER_BACKEND" == lsof ]]; then
      ppid="$(ps -o ppid= -p "$pid" 2>/dev/null)" || ppid=""
      ppid="${ppid//[[:space:]]/}"
      # No parent to read: the process exited, or ps failed. Not ours, so
      # a real holder whose parent ps could not name still counts.
      [[ "$ppid" =~ ^[0-9]+$ ]] || break
    else
      read -r stat 2>/dev/null <"/proc/$pid/stat" || return 0
      rest="${stat##*) }"
      ah_split_words fields "$rest"
      ppid="${fields[1]:-}"
    fi
    pid="$ppid"
  done
  [[ "$_AH_HOLDER_BACKEND" == lsof ]] && _ah_ours_memo[$first]="$verdict"
  return "$verdict"
}

# The name of process PID, for messages: /proc/PID/comm, or `ps -o comm=`
# (which macOS spells as a path; its last component is kept). `?` when the
# process is gone.
ah_holder_comm() {
  local comm=""
  if [[ "$_AH_HOLDER_BACKEND" == lsof ]]; then
    comm="$(ps -o comm= -p "$1" 2>/dev/null)" || comm=""
    comm="${comm%"${comm##*[![:space:]]}"}"
    comm="${comm##*/}"
  else
    comm="$(cat "/proc/$1/comm" 2>/dev/null)" || comm=""
  fi
  printf '%s\n' "${comm:-?}"
}

# The start identity of process PID, or nothing (and status 1) when it is not
# a live process: field 22 of /proc/PID/stat (start time in clock ticks since
# boot) where there is a /proc, else its `lstart` in the C locale and in UTC,
# marked ` UTC` (`Tue Nov  3 09:14:05 2026 UTC`). These are exactly the two
# spellings scripts/run-test-suite.sh's suite_owner_start_identity writes, and
# the choice is made the same way -- by whether /proc exists, not by the holder
# backend -- so a use-stamp written by one run compares equal in the next.
# AH_PROCESS_START_IDENTITY=lstart forces the macOS spelling on a host with a
# /proc, which is how the tests exercise it (proc forces the other).
ah_process_start_identity() {
  local pid="$1" stat rest fields=() lstart use_proc=0
  [[ "$pid" =~ ^[0-9]+$ ]] || return 1
  case "${AH_PROCESS_START_IDENTITY:-}" in
  lstart) use_proc=0 ;;
  proc) use_proc=1 ;;
  *) [[ -r /proc/self/stat ]] && use_proc=1 ;;
  esac
  if ((use_proc)); then
    read -r stat 2>/dev/null <"/proc/$pid/stat" || return 1
    rest="${stat##*) }"
    ah_split_words fields "$rest"
    [[ -n "${fields[19]:-}" ]] || return 1
    printf '%s\n' "${fields[19]}"
  else
    lstart="$(LC_ALL=C TZ=UTC0 ps -o lstart= -p "$pid" 2>/dev/null | awk '{$1 = $1; print}')"
    [[ -n "$lstart" ]] || return 1
    printf '%s UTC\n' "$lstart"
  fi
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
  _ah_ours_memo=()
  if [[ "$_AH_HOLDER_BACKEND" == lsof ]]; then
    _ah_holder_scan_lsof "$@"
  else
    _ah_holder_scan_proc "$@"
  fi
}

# The /proc backend of ah_holder_scan.
_ah_holder_scan_proc() {
  local p pid line path how args a stat rest state flags prefix entry
  local finds=() entries=() fields=()
  for prefix in "$@"; do
    finds+=(-o -lname "$prefix*")
  done
  # Links: cwd, exe, and every fd. One `find` over all of /proc rather than a
  # readlink per entry; unreadable entries are skipped silently and handled
  # by the argv rule below.
  ah_split_lines entries "$(find /proc/[0-9]*/cwd /proc/[0-9]*/exe /proc/[0-9]*/fd/ -maxdepth 1 \
    \( -false "${finds[@]}" \) -printf '%p %l\n' 2>/dev/null)"
  for entry in "${entries[@]}"; do
    # `<link> <target>`: /proc link names have no spaces, targets may.
    path="${entry%% *}"
    line="${entry#"$path"}"
    line="${line# }"
    [[ -n "$path" ]] || continue
    pid="${path#/proc/}"
    pid="${pid%%/*}"
    case "$path" in
    */cwd) how=cwd ;;
    */exe) how=exe ;;
    *) how=fd ;;
    esac
    _ah_holder_emit "$pid" "$how" "$line" "$@"
  done

  # Mapped files, including ones whose fd has been closed.
  local greps=()
  for prefix in "$@"; do
    greps+=(-e "$prefix")
  done
  ah_split_lines entries "$(grep -F -H "${greps[@]}" /proc/[0-9]*/maps 2>/dev/null)"
  for line in "${entries[@]}"; do
    pid="${line#/proc/}"
    pid="${pid%%/*}"
    _ah_holder_emit "$pid" mmap "${line#*:}" "$@"
  done

  # CARGO_TARGET_DIR / CARGO_BUILD_TARGET_DIR in the environment.
  # NUL-separated, turned into lines: a shell variable cannot carry NULs, and
  # a target dir path with a newline in it is not one Cargo would accept anyway.
  ah_split_lines entries "$(grep -a -z -H -E '^CARGO(_BUILD)?_TARGET_DIR=' /proc/[0-9]*/environ 2>/dev/null | tr '\0' '\n')"
  for line in "${entries[@]}"; do
    [[ "$line" == /proc/* ]] || continue
    pid="${line#/proc/}"
    pid="${pid%%/*}"
    _ah_holder_emit "$pid" env "${line#*=}/" "$@"
  done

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
      ah_split_words fields "$rest"
      state="${fields[0]:-}"
      flags="${fields[6]:-0}"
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

# Emit each `<pid> TAB <how> TAB <path>` record of LISTING ($1) that lies
# under one of the prefixes (the rest of the arguments).
_ah_holder_emit_records() {
  local listing="$1" entry entries=() _rec_a _rec_b _rec_c
  shift
  ah_split_lines entries "$listing"
  for entry in "${entries[@]}"; do
    ah_split_record "$entry"
    [[ -n "$_rec_a" ]] || continue
    _ah_holder_emit "$_rec_a" "$_rec_b" "$_rec_c" "$@"
  done
  return 0
}

# The lsof backend of ah_holder_scan (see the header). Three listings, each
# filtered to the prefixes by one awk before bash sees a line: a busy Linux
# host lists over a million open files (measured: 1.4M lines in 4.6 s), and a
# loop per line would take minutes.
_ah_holder_scan_lsof() {
  local listing bound=()
  command -v timeout >/dev/null 2>&1 && bound=(timeout 300)

  # cwd, exe, fds and mapped files. `-F pfn`: a `p<pid>` line per process,
  # then `f<fd>` and `n<name>` per file. -w drops the warnings for processes
  # lsof may not read (another user's); those are judged by their argv below.
  # lsof's own -S timeout (15 s) bounds a stat on a hung mount, and the outer
  # `timeout` the whole listing. lsof's exit status follows its listing, as
  # `LSOF_EXIT <status>`, so that a listing cut short is not mistaken for a
  # complete one; any status but 0 holds everything, as does a listing without
  # the caller's own process. lsof exits 1 for a listing it could not finish
  # for some process, and -w hides why, so 1 is not taken as complete either
  # (measured on Linux as an ordinary user: 0, warnings and all; not yet
  # measured on macOS, where a 1 would show as "keeping everything").
  listing="$({
    "${bound[@]}" lsof -n -P -w -F pfn 2>/dev/null
    echo "LSOF_EXIT $?"
  } | awk -v self="$$" '
    BEGIN { for (i = 1; i < ARGC; i++) prefixes[i] = ARGV[i]; n = ARGC - 1; ARGC = 1 }
    /^LSOF_EXIT / { exit_status = $2; have_exit = 1; next }
    /^p/ { pid = substr($0, 2); if (pid == self) seen = 1; next }
    /^f/ {
      fd = substr($0, 2)
      if (fd == "cwd" || fd == "rtd") how = "cwd"
      else if (fd == "txt") how = "exe"
      else if (fd == "mem" || fd == "DEL" || fd == "mmap") how = "mmap"
      else how = "fd"
      next
    }
    /^n/ {
      name = substr($0, 2)
      for (i = 1; i <= n; i++) if (index(name, prefixes[i])) { print pid "\t" how "\t" name; break }
    }
    END { print ((seen && have_exit && exit_status == "0") ? "COMPLETE" : "INCOMPLETE " exit_status) }' "$@")" || true
  if [[ "$listing" != *COMPLETE || "$listing" == *INCOMPLETE* ]]; then
    printf 'ALL\tlsof failed (%s) or did not list this process (pid %s), so holders are unknown\n' \
      "${listing##*INCOMPLETE}" "$$"
    return 0
  fi
  listing="${listing%COMPLETE}"
  _ah_holder_emit_records "$listing" "$@"

  # CARGO_TARGET_DIR / CARGO_BUILD_TARGET_DIR, from the environment ps prints
  # after the command (only for this user's processes, as with /proc). procps
  # spells that BSD-style `e`; macOS's ps reads `e` as -e (every process, as
  # -A) and wants -E. The value is taken from the prefix to the next space:
  # the prefix itself may contain spaces, but a dir name under it cannot be
  # told from the next variable.
  # A ps that fails, or whose listing of this process shows no environment
  # (some macOS releases, a hardened process), leaves every dev shell's
  # CARGO_TARGET_DIR unseen, so it holds everything: an idle shell's dir
  # would otherwise look unheld.
  local env_flags=-axEww
  case "$(ps --version 2>/dev/null)" in *procps*) env_flags=axeww ;; esac
  listing="$({
    ps "$env_flags" -o pid=,command= 2>/dev/null
    echo "PS_EXIT $?"
  } | awk -v self="$$" '
    BEGIN { for (i = 1; i < ARGC; i++) prefixes[i] = ARGV[i]; n = ARGC - 1; ARGC = 1 }
    /^PS_EXIT / { exit_status = $2; next }
    {
      pid = $1
      if (pid == self && index($0, " PATH=")) env_seen = 1
      for (v = 1; v <= 2; v++) {
        var = (v == 1 ? " CARGO_TARGET_DIR=" : " CARGO_BUILD_TARGET_DIR=")
        for (i = 1; i <= n; i++) {
          rest = $0
          while ((at = index(rest, var prefixes[i])) > 0) {
            rest = substr(rest, at + length(var))
            value = substr(rest, length(prefixes[i]) + 1)
            sub(/ .*/, "", value)
            print pid "\tenv\t" prefixes[i] value "/"
            rest = substr(rest, length(prefixes[i]) + 1)
          }
        }
      }
    }
    END { print ((exit_status == "0" && env_seen) ? "COMPLETE" : "INCOMPLETE " exit_status) }' "$@")" || true
  if [[ "$listing" != *COMPLETE || "$listing" == *INCOMPLETE* ]]; then
    printf 'ALL\tps failed (%s) or showed no environment for this process (pid %s), so CARGO_TARGET_DIR holders are unknown\n' \
      "${listing##*INCOMPLETE}" "$$"
    return 0
  fi
  listing="${listing%COMPLETE}"
  _ah_holder_emit_records "$listing" "$@"

  # argv, for every process: every word that contains a prefix, from the
  # prefix to the next space (the same caveat as above).
  listing="$({
    ps axww -o pid=,args= 2>/dev/null
    echo "PS_EXIT $?"
  } | awk -v self="$$" '
    BEGIN { for (i = 1; i < ARGC; i++) prefixes[i] = ARGV[i]; n = ARGC - 1; ARGC = 1 }
    /^PS_EXIT / { exit_status = $2; next }
    {
      pid = $1
      if (pid == self) seen = 1
      sub(/^ *[0-9]+ /, "")
      for (i = 1; i <= n; i++) {
        rest = $0
        while ((at = index(rest, prefixes[i])) > 0) {
          rest = substr(rest, at + length(prefixes[i]))
          value = rest
          sub(/ .*/, "", value)
          print pid "\targv\t" prefixes[i] value "/"
        }
      }
    }
    END { print ((exit_status == "0" && seen) ? "COMPLETE" : "INCOMPLETE " exit_status) }' "$@")" || true
  if [[ "$listing" != *COMPLETE || "$listing" == *INCOMPLETE* ]]; then
    printf 'ALL\tps failed (%s) or did not list this process (pid %s), so argv holders are unknown\n' \
      "${listing##*INCOMPLETE}" "$$"
    return 0
  fi
  listing="${listing%COMPLETE}"
  _ah_holder_emit_records "$listing" "$@"
  return 0
}

# Print `<pid> <name> <how>` for the first live cargo that builds into TARGET
# (a dir directly under the root), or nothing. A live cargo is a process named
# `cargo` or `cargo-*` (cargo-nextest, cargo-clippy, ...; also nixpkgs'
# `.cargo-wrapped` and `.cargo-*-wrapped` behind a wrapProgram wrapper) other
# than the caller's own, whose CARGO_TARGET_DIR or CARGO_BUILD_TARGET_DIR names
# TARGET (`env`), whose argv names it after `--target-dir` (`argv`), or whose
# cwd lies in the checkout whose workspace id TARGET is named after (`cwd`),
# which is how a dev shell's cargo finds it. A target named only in a cargo
# config file's `build.target-dir` is not seen.
#
# The unit pruner's age rule needs this and the holder scan cannot supply it:
# a test run that rebuilt nothing leaves its binaries days old by every record,
# and between two binaries none is held, while CARGO_TARGET_DIR naming the
# target itself is carried by every idle shell on the checkout too (#692
# review). Telling a cargo from a shell by its name is what separates them.
# Needs ah_workspace_id (scripts/lib/cargo-target-root.sh).
ah_live_cargo_for_target() {
  local target="${1%/}" canonical id pid name cwd env_line dir var candidates entry entries=()
  canonical="$(cd "$target" 2>/dev/null && pwd -P)" || canonical="$target"
  id="${target##*/}"
  if [[ "$_AH_HOLDER_BACKEND" == lsof ]]; then
    candidates="$(ps axww -o pid=,comm= 2>/dev/null)" || candidates=""
  else
    candidates="$(for p in /proc/[0-9]*; do
      read -r name 2>/dev/null <"$p/comm" && printf '%s %s\n' "${p#/proc/}" "$name"
    done)"
  fi
  ah_split_lines entries "$candidates"
  for entry in "${entries[@]}"; do
    # `<pid> <name>`, the pid right-aligned by ps: what `read -r pid name` took.
    entry="${entry#"${entry%%[![:space:]]*}"}"
    pid="${entry%%[[:space:]]*}"
    name="${entry#"$pid"}"
    name="${name#"${name%%[![:space:]]*}"}"
    name="${name%"${name##*[![:space:]]}"}"
    [[ -n "$pid" ]] || continue
    name="${name##*/}"
    [[ "$name" == cargo || "$name" == cargo-* || "$name" == .cargo-wrapped || "$name" == .cargo-*-wrapped ]] || continue
    ah_holder_is_ours "$pid" && continue
    # The environment it was started with.
    if [[ "$_AH_HOLDER_BACKEND" == lsof ]]; then
      case "$(ps --version 2>/dev/null)" in
      *procps*) env_line="$(ps eww -o command= -p "$pid" 2>/dev/null)" ;;
      *) env_line="$(ps -Eww -o command= -p "$pid" 2>/dev/null)" ;;
      esac
    else
      env_line="$(tr '\0' ' ' 2>/dev/null <"/proc/$pid/environ")"
    fi
    for dir in "$target" "$canonical"; do
      for var in CARGO_TARGET_DIR CARGO_BUILD_TARGET_DIR; do
        if [[ " $env_line " == *" $var=$dir "* || " $env_line " == *" $var=$dir/ "* ]]; then
          printf '%s %s env\n' "$pid" "$name"
          return 0
        fi
      done
    done
    # `--target-dir DIR` or `--target-dir=DIR` on its command line.
    if [[ "$_AH_HOLDER_BACKEND" == lsof ]]; then
      env_line="$(ps -ww -o args= -p "$pid" 2>/dev/null)"
    else
      env_line="$(tr '\0' ' ' 2>/dev/null <"/proc/$pid/cmdline")"
    fi
    for dir in "$target" "$canonical"; do
      if [[ " $env_line " == *" --target-dir $dir "* || " $env_line " == *" --target-dir $dir/ "* ||
        " $env_line " == *" --target-dir=$dir "* || " $env_line " == *" --target-dir=$dir/ "* ]]; then
        printf '%s %s argv\n' "$pid" "$name"
        return 0
      fi
    done
    # Its cwd, and each dir above it, against the checkout the target is named after.
    if [[ "$_AH_HOLDER_BACKEND" == lsof ]]; then
      cwd="$(lsof -a -n -P -w -p "$pid" -d cwd -Fn 2>/dev/null | sed -n 's/^n//p' | head -n 1)"
    else
      cwd="$(readlink "/proc/$pid/cwd" 2>/dev/null)"
    fi
    while [[ "$cwd" == /?* ]]; do
      if [[ "$(ah_workspace_id "$cwd")" == "$id" ]]; then
        printf '%s %s cwd\n' "$pid" "$name"
        return 0
      fi
      cwd="${cwd%/*}"
    done
  done
  return 0
}

# Print `<pid> TAB <cwd>` for every live process whose cwd can be read: from
# /proc/PID/cwd, or lsof's `cwd` entries. The caller's own tree is included;
# the caller excludes it (ah_holder_is_ours) for the cwds it acts on. The LRU
# sweep maps each cwd's checkout to its target dirs (a session that is alive
# but has nothing open in its target, #692's m1 run). A process whose cwd
# this user cannot read is missing here, and is judged by the holder scan as
# before. An lsof listing that fails, times out or does not list the caller
# prints `ALL TAB <why>` instead, as ah_holder_scan does: a checkout hold
# that silently vanished would be #692's outcome again.
ah_process_cwds() {
  local listing bound=()
  if [[ "$_AH_HOLDER_BACKEND" == lsof ]]; then
    command -v timeout >/dev/null 2>&1 && bound=(timeout 300)
    listing="$({
      "${bound[@]}" lsof -n -P -w -d cwd -F pn 2>/dev/null
      echo "LSOF_EXIT $?"
    } | awk -v self="$$" '
      /^LSOF_EXIT / { exit_status = $2; next }
      /^p/ { pid = substr($0, 2); if (pid == self) seen = 1; next }
      /^n/ { print pid "\t" substr($0, 2) }
      END { if (!(seen && exit_status == "0")) print "ALL\tlsof -d cwd failed (" exit_status ") or did not list this process, so checkouts in use are unknown" }')" || true
    printf '%s\n' "$listing"
  else
    find /proc/[0-9]*/cwd -maxdepth 0 -printf '%p\t%l\n' 2>/dev/null |
      sed -n 's|^/proc/\([0-9]*\)/cwd\t\(/.*\)$|\1\t\2|p'
  fi
  return 0
}

# Print every mount point under any PREFIX (spelled as for ah_holder_scan),
# one per line, with a trailing `/`. Removing a directory with a mount point
# below it would recurse into the mounted filesystem -- a leftover FUSE or bind
# mount from a test -- and delete what it exposes, which can be anything on
# the host. Read from field 5 of /proc/self/mountinfo, octal-escaped
# (proc_pid_mountinfo(5)), wherever there is one; on macOS from mount(8).
ah_mount_points_under() {
  local mp prefix points entries=()
  if [[ -r /proc/self/mountinfo ]]; then
    points="$(awk '{ print $5 }' /proc/self/mountinfo 2>/dev/null |
      sed -e 's/\\040/ /g' -e 's/\\011/\t/g' -e 's/\\134/\\/g')"
  else
    points="$(mount 2>/dev/null | _ah_mount_points_from_mount_output)"
  fi
  ah_split_lines entries "$points"
  for mp in "${entries[@]}"; do
    for prefix in "$@"; do
      if [[ "$mp/" == "$prefix"?* ]]; then
        printf '%s/\n' "$mp"
        break
      fi
    done
  done
  return 0
}

# The mount points in mount(8)'s output on stdin, one per line. macOS prints
# `<device> on <path> (<type>, <options>)`, Linux `<device> on <path> type
# <type> (<options>)`; a device may contain spaces (`map auto_home`), so the
# path starts after the first ` on ` and ends before the last ` (` or ` type `.
_ah_mount_points_from_mount_output() {
  awk '{
    at = index($0, " on "); if (!at) next
    p = substr($0, at + 4)
    if (match(p, / type [^ ]+ \([^()]*\)$/)) p = substr(p, 1, RSTART - 1)
    else if (match(p, / \([^()]*\)$/)) p = substr(p, 1, RSTART - 1)
    print p
  }'
}

# True when someone holds an flock on FILE, the way a running cargo holds a
# `.cargo-lock`: a non-blocking exclusive flock fails. The probe's own lock is
# released as soon as `true` exits.
ah_flock_is_held() {
  ! flock -n -x "$1" true 2>/dev/null
}
