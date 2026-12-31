# shellcheck shell=bash
# SPDX-FileCopyrightText: 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# The lock and the journal of a git hooks directory H:
# Reprobuild's hook specification, "The lock and the journal". Sourced by
# scripts/install-git-hooks.sh; bash 3.2, Linux and macOS.
#
#   facet_lock_take <H> <owner> <seconds>  waits at most that long
#   facet_lock_check                       before each write: still ours?
#   facet_lock_release                     the verified removal
#
# Each returns 0, or non-zero with the reason in facet_lock_reason.

facet_lock_dir=""    # the lock held, or empty
facet_lock_record="" # this writer's record
facet_lock_nonce=""
facet_lock_reason=""
facet_lock_note="" # what was taken away, for the caller to report
facet_lock_renewer=""
readonly FACET_LOCK_OLD_SECONDS=600
readonly FACET_LOCK_RENEW_SECONDS="${FACET_LOCK_RENEW_SECONDS:-60}"

_facet_mtime() { stat -c %Y -- "$1" 2>/dev/null || stat -f %m -- "$1" 2>/dev/null; }

_facet_pid_namespace() {
  local ns
  ns="$(readlink /proc/self/ns/pid 2>/dev/null)" || ns=""
  ns="${ns#pid:[}"
  ns="${ns%]}"
  case "$ns" in '' | *[!0-9]*) echo - ;; *) echo "$ns" ;; esac
}

# `running`, `gone` or `unknown` for pid $1. "Not permitted" means it runs; a
# zombie does not.
_facet_pid_state() {
  local said state
  if ! said="$(LC_ALL=C kill -0 "$1" 2>&1)"; then
    case "$said" in
    *"No such process"*) echo gone && return ;;
    *ermitted*) ;;
    *) echo unknown && return ;;
    esac
  fi
  state="$(LC_ALL=C ps -o stat= -p "$1" 2>/dev/null)" || state=""
  case "$state" in
  *Z*) echo gone ;;
  '') echo unknown ;;
  *) echo running ;;
  esac
}

# The start time of pid $1, in the one text every reader on this host gets;
# nothing when it cannot be read.
_facet_start() {
  local stat boot start
  if [ -r /proc/sys/kernel/random/boot_id ]; then
    stat="$(cat "/proc/$1/stat" 2>/dev/null)" && boot="$(cat /proc/sys/kernel/random/boot_id)" || return 1
    # Field 22, counted after the last `)`, where field 3 starts.
    # shellcheck disable=SC2086
    set -- ${stat##*)}
    [ $# -ge 20 ] && echo "$boot:${20}"
  else
    start="$(LC_ALL=C TZ=UTC ps -o lstart= -p "$1" 2>/dev/null)" || return 1
    start="${start#"${start%%[! ]*}"}"
    start="${start%"${start##*[! ]}"}"
    [ -n "$start" ] && echo "${start// /_}"
  fi
}

# Whether $2 (a file or directory in H, $1) is more than ten minutes older, or
# more than ten minutes newer, than a probe file created now. When either time
# cannot be read, it is not old.
_facet_is_old() {
  local clock="$1/.facets.clock.$facet_lock_nonce" now then
  : >"$clock" 2>/dev/null || return 1
  now="$(_facet_mtime "$clock")" || now=""
  rm -f -- "$clock"
  then="$(_facet_mtime "$2")" || then=""
  [ -n "$now" ] && [ -n "$then" ] || return 1
  [ $((now - then)) -gt $FACET_LOCK_OLD_SECONDS ] || [ $((then - now)) -gt $FACET_LOCK_OLD_SECONDS ]
}

# Whether the holder named by record $3, in lock or breaker $2 of H ($1), is
# known to be gone.
_facet_is_stale() {
  local hooks="$1" dir="$2" pid host namespace start count seen
  # shellcheck disable=SC2086
  set -f && set -- $3 && set +f
  count=$# pid="${2:-}" host="${3:-}" namespace="${4:-}" start="${5:-}"
  case "$pid" in '' | *[!0-9]*) count=0 ;; esac
  if [ "$count" = 3 ]; then # before revision 10e: old AND gone
    [ "$(_facet_pid_state "$pid")" = gone ] && _facet_is_old "$hooks" "$dir/owner"
    return
  fi
  if [ "$count" = 6 ] && [ "$host" = "$(uname -n)" ] && [ "$namespace" = "$(_facet_pid_namespace)" ]; then
    case "$(_facet_pid_state "$pid")" in
    gone) return 0 ;;
    running)
      seen="$(_facet_start "$pid")" || seen=""
      if [ -n "$seen" ] && [ -n "$start" ]; then
        [ "$seen" != "$start" ]
        return
      fi
      ;;
    esac
  fi
  _facet_is_old "$hooks" "$dir/owner"
}

# Write this writer's record into directory $1 and link it as its owner. The
# link fails when another record is there.
_facet_link() {
  local own="$1/owner.$facet_lock_nonce"
  printf '%s\n' "$facet_lock_record" >"$own" 2>/dev/null || return 1
  if ln -- "$own" "$1/owner" 2>/dev/null; then
    touch -c -- "$own"
    return 0
  fi
  rm -f -- "$own"
  return 1
}

# Take directory $1 (a lock or a breaker of H, $2) once, without waiting. 0:
# held. 1: somebody else's, or not old enough to claim. 2: it can never be
# taken, with the reason.
_facet_try() {
  if mkdir -- "$1" 2>/dev/null; then
    _facet_link "$1"
    return
  fi
  if [ -L "$1" ] || { [ -e "$1" ] && [ ! -d "$1" ]; }; then
    facet_lock_reason="$1 exists and is not a lock directory; remove it and run this again."
    return 2
  fi
  if [ ! -e "$1" ]; then
    [ -w "$2" ] && return 1
    facet_lock_reason="cannot create $1"
    return 2
  fi
  # Its writer died before it recorded itself: claimed, never taken away.
  if [ ! -e "$1/owner" ] && _facet_is_old "$2" "$1"; then
    if [ ! -w "$1" ]; then
      facet_lock_reason="$1 names no holder and is not writable; remove it by hand and run this again."
      return 2
    fi
    _facet_link "$1"
    return
  fi
  return 1
}

# The verified removal: take directory $1 away as $1.<$2>.<nonce>, expecting
# record $3 in it. 0: removed. 1: it was not there. 2: another record was in
# it, now put back where possible; the caller writes nothing more.
_facet_remove() {
  local dir="$1" away="$1.$2.$facet_lock_nonce" expected="$3" found nonce
  mv -- "$dir" "$away" 2>/dev/null || return 1
  found="$(cat "$away/owner" 2>/dev/null)" || found=""
  if [ -z "$found" ] || [ "$found" = "$expected" ]; then
    rm -rf -- "${away:?}"
    return 0
  fi
  # shellcheck disable=SC2086
  nonce="$(set -f && set -- $found && [ $# = 6 ] && echo "$6")" || nonce=""
  case "$nonce" in *[!0-9a-f]*) nonce="" ;; esac
  if mkdir -- "$dir" 2>/dev/null; then
    { [ -z "$nonce" ] || ln -- "$away/owner" "$dir/owner.$nonce" 2>/dev/null; } &&
      ln -- "$away/owner" "$dir/owner" 2>/dev/null
  fi
  rm -rf -- "${away:?}"
  facet_lock_reason="$dir held the record '$found' where '$expected' was expected; another writer has the hooks directory."
  return 2
}

# Take away the lock $2 of H ($1) whose record $3 was judged stale, under the
# breaker. 0: go on waiting or taking. 2: stop.
_facet_break() {
  local hooks="$1" lock="$2" judged="$3" breaker="$2.break" held status=0 done=0
  _facet_try "$breaker" "$hooks" || {
    status=$?
    [ "$status" = 2 ] && return 2
    held="$(cat "$breaker/owner" 2>/dev/null)" || held=""
    if [ -n "$held" ] && _facet_is_stale "$hooks" "$breaker" "$held"; then
      _facet_remove "$breaker" stale "$held"
      [ $? != 2 ] || return 2
    fi
    return 0
  }
  if [ "$(cat "$lock/owner" 2>/dev/null)" = "$judged" ] && _facet_is_stale "$hooks" "$lock" "$judged" &&
    [ "$(cat "$lock/owner" 2>/dev/null)" = "$judged" ] &&
    [ "$(cat "$breaker/owner" 2>/dev/null)" = "$facet_lock_record" ]; then
    _facet_remove "$lock" stale "$judged"
    case $? in
    0) facet_lock_note="removed a stale hooks-directory lock $lock ($judged; its holder is gone, or gave no sign of life for ten minutes)" ;;
    2) done=2 ;;
    esac
  fi
  if [ "$(cat "$breaker/owner" 2>/dev/null)" = "$facet_lock_record" ]; then
    _facet_remove "$breaker" release "$facet_lock_record"
    [ $? != 2 ] || done=2
  fi
  return "$done"
}

facet_lock_take() {
  local hooks="$1" lock="$1/.facets.lock" deadline=$((SECONDS + $3)) held start status
  facet_lock_nonce="$(od -An -N8 -tx1 /dev/urandom | tr -d ' \n')"
  start="$(_facet_start $$)" || start=""
  if [ ${#facet_lock_nonce} != 16 ] || [ -z "$start" ]; then
    facet_lock_reason="cannot make this writer's lock record (no random number or no start time)"
    return 1
  fi
  facet_lock_record="$2 $$ $(uname -n) $(_facet_pid_namespace) $start $facet_lock_nonce"
  while :; do
    status=0
    _facet_try "$lock" "$hooks" || status=$?
    [ "$status" != 2 ] || return 1
    if [ "$status" = 0 ]; then
      facet_lock_dir="$lock"
      # Renewed while a step runs long; ends with this writer.
      (
        trap - EXIT
        while sleep "$FACET_LOCK_RENEW_SECONDS" && kill -0 $$ 2>/dev/null; do touch -c -- "$lock/owner.$facet_lock_nonce"; done
      ) </dev/null >/dev/null 2>&1 &
      facet_lock_renewer=$!
      return 0
    fi
    held="$(cat "$lock/owner" 2>/dev/null)" || held=""
    if [ -n "$held" ] && _facet_is_stale "$hooks" "$lock" "$held"; then
      _facet_break "$hooks" "$lock" "$held" || return 1
    fi
    if [ "$SECONDS" -ge "$deadline" ]; then
      facet_lock_reason="the hooks directory's lock $lock is still held after ${3}s (${held:-its holder recorded nothing yet}). Nothing was written. Run this again once that install finishes."
      return 1
    fi
    sleep 0.1 2>/dev/null || sleep 1
  done
}

facet_lock_check() {
  local found
  [ -n "$facet_lock_dir" ] || {
    facet_lock_reason="the hooks directory's lock is not held"
    return 1
  }
  found="$(cat "$facet_lock_dir/owner" 2>/dev/null)" || found=""
  [ "$found" = "$facet_lock_record" ] && return 0
  facet_lock_reason="this writer ($facet_lock_record) lost the lock $facet_lock_dir to '${found:-no record}'; it writes nothing more."
  return 1
}

facet_lock_release() {
  local dir="$facet_lock_dir" status=0
  [ -n "$dir" ] || return 0
  if [ -n "$facet_lock_renewer" ]; then
    kill "$facet_lock_renewer" 2>/dev/null
    wait "$facet_lock_renewer" 2>/dev/null
    facet_lock_renewer=""
  fi
  facet_lock_check || status=1
  facet_lock_dir=""
  [ "$status" = 0 ] || return 1
  _facet_remove "$dir" release "$facet_lock_record" || return 1
}

# --- The journal ----------------------------------------------------------------
#
# A writer changes a copy of H, the stage, and never H itself. facet_apply
# then records every difference in `H/.facets.journal`, brings H to the
# stage's state one rename at a time, and removes the journal. Each writer has
# a stage of its own beside H, `<H>.facet-stage.<pid>.<nonce>`. It stays while its
# journal is open and holds a copy of it, by which the next writer finds it to
# finish the run. Before a file is replaced or removed it is looked at again:
# one in neither its recorded old nor its new state is somebody else's change,
# and stops the run. A directory of H is never removed.
#
#   facet_resume <H> <owner>            finish an interrupted run; 0 also when
#                                       there is none
#   facet_stage <H>                     copy H, under the lock, to
#                                       facet_stage_dir
#   facet_apply <H> <owner> <command>   H becomes the stage
#   facet_stage_drop <H>                give the stage up, unless its journal
#                                       is open

facet_temp=""      # the temporary being renamed into place, for a clean-up
facet_stage_dir="" # this writer's stage, while it exists
_facet_before=""   # H as facet_stage copied it

_facet_sha256() {
  local sum
  if command -v sha256sum >/dev/null 2>&1; then
    sum="$(sha256sum <"$1")" || return 1
  else
    sum="$(shasum -a 256 <"$1")" || return 1
  fi
  echo "${sum%% *}"
}

_facet_mode() { stat -c %a -- "$1" 2>/dev/null || stat -f %Lp -- "$1" 2>/dev/null; }

# The recorded state of path $1: its sha256, `-` when it is absent, `other`
# for anything but a regular file.
_facet_state() {
  if [ -L "$1" ]; then
    echo other
  elif [ -f "$1" ]; then
    _facet_sha256 "$1"
  elif [ -e "$1" ]; then
    echo other
  else
    echo -
  fi
}

# Every entry of directory $1 but its directories, with type, mode and sha256:
# equal text for an equal directory. One call each for all files.
_facet_list() {
  local sums="sha256sum" modes="stat -c %f:%n"
  command -v sha256sum >/dev/null 2>&1 || sums="shasum -a 256"
  stat -c %f / >/dev/null 2>&1 || modes="stat -f %p:%N"
  # shellcheck disable=SC2086 # the commands are words.
  (
    cd -- "$1" || exit 1
    find . \( -name '.facets.*' -o -name '.ah-install.*' \) -prune -o ! -type d -exec $modes {} + &&
      find . \( -name '.facets.*' -o -name '.ah-install.*' \) -prune -o -type f -exec $sums {} +
  ) | LC_ALL=C sort
}

facet_stage() {
  local entry
  facet_stage_dir="$1.facet-stage.$$.$facet_lock_nonce"
  mkdir -m 0700 -- "$facet_stage_dir" || {
    facet_lock_reason="cannot create $facet_stage_dir"
    facet_stage_dir=""
    return 1
  }
  _facet_before="$(_facet_list "$1")"
  for entry in "$1"/* "$1"/.[!.]* "$1"/..?*; do
    [ -e "$entry" ] || [ -L "$entry" ] || continue
    case "${entry##*/}" in .facets.* | .ah-install.*) continue ;; esac
    cp -pPR -- "$entry" "$facet_stage_dir/" || {
      facet_lock_reason="cannot copy $entry (every file in $1 must be readable)"
      return 1
    }
  done
}

facet_stage_drop() {
  local stage="$facet_stage_dir"
  [ -n "$stage" ] || return 0
  facet_stage_dir=""
  [ -f "$stage/.facets.journal" ] && cmp -s "$stage/.facets.journal" "$1/.facets.journal" && return 0
  rm -rf -- "${stage:?}"
}

_facet_temp_name() {
  case "$1" in
  */*) echo "${1%/*}/.${1##*/}.tmp.$2" ;;
  *) echo ".$1.tmp.$2" ;;
  esac
}

# Whether $1 (path $2 of H) is still in its old ($3) or its new ($4) state;
# otherwise the reason. Asked right before each change.
_facet_expected() {
  local now
  now="$(_facet_state "$1")" || now=unreadable
  [ "$now" = "$3" ] || [ "$now" = "$4" ] || {
    facet_lock_reason="$1 is in neither of the two states recorded for it (now $now, old $3, new $4): somebody changed it. It is left as it is and nothing more is written"
    return 1
  }
}

# Bring H ($1) to the stage's ($2) state for the journal rows on stdin: first
# the files in <event>.d, then the slots and other files of H, last what goes
# away. Content that moves is so in its new place before its old one changes.
_facet_write() {
  local hooks="$1" stage="$2" phase path target rows row old new
  rows="$(cat)"
  for phase in facets files gone; do
    while IFS= read -r row; do
      [ -n "$row" ] || continue
      new="${row##* }" old="${row% *}" path="${row% * *}"
      old="${old##* }" target="$hooks/$path"
      if [ "$new" = - ]; then
        [ "$phase" = gone ] && [ -e "$target" ] || continue
        facet_lock_check && _facet_expected "$target" "$path" "$old" "$new" || return 1
        rm -f -- "$target" || {
          facet_lock_reason="cannot remove $target"
          return 1
        }
        continue
      fi
      case "$phase:$path" in
      facets:*/*)
        [ -d "$hooks/${path%/*}" ] || {
          facet_lock_check || return 1
          mkdir -m 0755 -- "$hooks/${path%/*}" || {
            facet_lock_reason="cannot create $hooks/${path%/*}"
            return 1
          }
        }
        ;;
      files:*/*) continue ;;
      files:*) ;;
      *) continue ;;
      esac
      [ "$(_facet_state "$stage/$path")" = "$new" ] || {
        [ "$(_facet_state "$target")" = "$new" ] && continue
        facet_lock_reason="the content for $target is gone from $stage"
        return 1
      }
      if [ "$(_facet_state "$target")" = "$new" ] &&
        [ "$(_facet_mode "$target")" = "$(_facet_mode "$stage/$path")" ]; then
        continue
      fi
      facet_temp="$hooks/$(_facet_temp_name "$path" $$)"
      facet_lock_reason=""
      cp -p -- "$stage/$path" "$facet_temp" && facet_lock_check &&
        _facet_expected "$target" "$path" "$old" "$new" && mv -f -- "$facet_temp" "$target" || {
        rm -f -- "$facet_temp"
        [ -n "$facet_lock_reason" ] || facet_lock_reason="cannot write $target"
        return 1
      }
      facet_temp=""
    done <<<"$rows"
  done
}

facet_apply() {
  local hooks="$1" stage="$facet_stage_dir" owner="$2" command="$3" path old new rows="" second="" journal="$1/.facets.journal"
  local changed="$1 changed while this install was prepared (an installer that does not take $1/.facets.lock, or an edit by hand); nothing was written. Run this again."
  [ "$(_facet_list "$hooks")" = "$_facet_before" ] || {
    facet_lock_reason="$changed"
    return 1
  }
  if [ -n "$_facet_before" ] && [ "$(_facet_list "$stage")" = "$_facet_before" ]; then
    facet_stage_drop "$hooks"
    return 0
  fi
  while IFS= read -r -d '' path; do
    path="${path#./}"
    case "$path" in
    .facets.second) second=yes && continue ;;
    .facets.failed)
      facet_lock_reason="cannot list the files of $hooks or $stage; nothing was written"
      return 1
      ;;
    esac
    # A temporary of this very run whose writer died is no hook.
    case "$path" in .*.tmp.$$ | */.*.tmp.$$) continue ;; esac
    # Listed already, from H.
    [ -z "$second" ] || { [ ! -e "$hooks/$path" ] && [ ! -L "$hooks/$path" ]; } || continue
    old="$(_facet_state "$hooks/$path")" && new="$(_facet_state "$stage/$path")" || {
      facet_lock_reason="cannot read $path; nothing was written"
      return 1
    }
    if [ "$old" = "$new" ]; then
      [ "$old" != other ] && [ "$(_facet_mode "$hooks/$path")" != "$(_facet_mode "$stage/$path")" ] || continue
    fi
    case "$old$new$path" in
    *other* | *$'\n'*)
      facet_lock_reason="$path is no regular file, or its name holds a newline; nothing was written"
      return 1
      ;;
    esac
    rows="$rows$path $old $new"$'\n'
  done < <(
    (cd -- "$hooks" && find . \( -name '.facets.*' -o -name '.ah-install.*' \) -prune -o ! -type d -print0) || printf '.facets.failed\0'
    printf '.facets.second\0'
    (cd -- "$stage" && find . -name '.facets.*' -prune -o ! -type d -print0) || printf '.facets.failed\0'
  )
  [ -n "$second" ] || {
    facet_lock_reason="cannot list the files of $hooks; nothing was written"
    return 1
  }
  if [ -n "$rows" ]; then
    facet_temp="$hooks/.facets.journal.tmp.$$"
    facet_lock_reason=""
    printf '# facet-journal v1 %s %s\n%s' "$owner" "$command" "$rows" >"$stage/.facets.journal" &&
      cp -- "$stage/.facets.journal" "$facet_temp" || {
      rm -f -- "$facet_temp"
      facet_lock_reason="cannot write $journal; nothing was written"
      return 1
    }
    # The rows were read after the comparison above. Compared once more, so
    # that each old state they record is the one the stage was copied from: an
    # edit recorded as an old state would be replaced.
    [ "$(_facet_list "$hooks")" = "$_facet_before" ] || {
      rm -f -- "$facet_temp"
      facet_lock_reason="$changed"
      return 1
    }
    facet_lock_check && mv -f -- "$facet_temp" "$journal" || {
      rm -f -- "$facet_temp"
      [ -n "$facet_lock_reason" ] || facet_lock_reason="cannot write $journal; nothing was written"
      return 1
    }
    facet_temp=""
    _facet_write "$hooks" "$stage" <<<"$rows" || return 1
    _facet_close "$hooks" || return 1
  fi
  facet_stage_drop "$hooks"
}

# Remove the journal once every file it lists is in its new state.
_facet_close() {
  local row path
  while IFS= read -r row; do
    path="${row% * *}"
    [ "$(_facet_state "$1/$path")" = "${row##* }" ] || {
      facet_lock_reason="$1/$path is not in the state the journal $1/.facets.journal records as new; the journal stays"
      return 1
    }
  done < <(tail -n +2 "$1/.facets.journal")
  facet_lock_check || return 1
  rm -f -- "$1/.facets.journal" || {
    facet_lock_reason="cannot remove $1/.facets.journal"
    return 1
  }
}

# Remove the temporaries named $1<pid> whose writer is gone.
_facet_clear_temps() {
  local name pid
  for name in "$1"*; do
    pid="${name##*.}"
    case "$pid" in '' | *[!0-9]*) continue ;; esac
    [ "$(_facet_pid_state "$pid")" != gone ] || rm -f -- "$name"
  done
}

facet_resume() {
  local hooks="$1" owner="$2" journal="$1/.facets.journal" stage="" dir pid first="" row path old new now missing=""
  # What a killed writer leaves that no journal needs.
  _facet_clear_temps "$hooks/.facets.journal.tmp."
  find "$hooks" -mindepth 1 -maxdepth 1 -name '.facets.clock.*' -mmin +10 -exec rm -f -- {} + 2>/dev/null
  for dir in "$hooks".facet-stage.*; do
    [ -d "$dir" ] && [ ! -L "$dir" ] || continue
    if [ -f "$dir/.facets.journal" ] && cmp -s "$dir/.facets.journal" "$journal"; then
      stage="$dir"
      continue
    fi
    # Given up by its writer: this one holds the lock.
    pid="${dir##*.facet-stage.}"
    pid="${pid%%.*}"
    case "$pid" in '' | *[!0-9]*) continue ;; esac
    if [ "$(_facet_pid_state "$pid")" = gone ] || [ -n "$(find "$dir" -prune -mmin +60 2>/dev/null)" ]; then
      rm -rf -- "${dir:?}"
    fi
  done
  [ -e "$journal" ] || [ -L "$journal" ] || return 0
  [ -f "$journal" ] && [ ! -L "$journal" ] && IFS= read -r first <"$journal"
  case "$first" in
  "# facet-journal v1 $owner "*) ;;
  *)
    facet_lock_reason="an install into $hooks was interrupted: $journal is open (its writer and the command that resumes it: ${first#'# facet-journal v1 '}). Nothing was written. Run that command first; where it cannot run, the journal lists each file with its old and new sha256 for a repair by hand."
    return 1
    ;;
  esac
  while IFS= read -r row; do
    new="${row##* }" old="${row% *}" path="${row% * *}"
    old="${old##* }"
    case "/$path/" in *//* | */../* | */./* | */*/*/*/*) path="" ;; esac
    [ -n "$path" ] || {
      facet_lock_reason="$journal holds a line this installer did not write: $row"
      return 1
    }
    _facet_expected "$hooks/$path" "$path" "$old" "$new" || {
      facet_lock_reason="$facet_lock_reason. $journal is open: put one of the two states back${stage:+ (the new one is $stage/$path)} and run this again."
      return 1
    }
    now="$(_facet_state "$hooks/$path")" || now=unreadable
    [ "$now" = "$new" ] || [ "$new" = - ] || [ "$(_facet_state "$stage/$path")" = "$new" ] ||
      missing="$missing $path (old $old, new $new)"
    _facet_clear_temps "$hooks/$(_facet_temp_name "$path" "")"
  done < <(tail -n +2 "$journal")
  # Without the stage nothing here can say what an absent file was to become.
  [ -n "$stage" ] || missing="${missing:- none}"
  [ -z "$missing" ] || {
    facet_lock_reason="the content an interrupted install meant to write is gone${stage:+ from $stage}. Files still in their old state:$missing. Look at $hooks, remove $journal by hand, then run this again."
    return 1
  }
  _facet_write "$hooks" "$stage" < <(tail -n +2 "$journal") || return 1
  _facet_close "$hooks" || return 1
  rm -rf -- "${stage:?}"
  facet_lock_note="finished the install into $hooks that was interrupted"
}
