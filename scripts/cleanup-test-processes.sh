#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Clean up long-lived processes that are owned by the Agent Harbor test suite.
#
# This script is intentionally conservative:
# - llm-api-proxy test servers are only killed when their command line points at
#   the current worktree.
# - WezTerm mux servers are only killed when they use the worktree-local socket
#   directory introduced by the test harness. Legacy `/tmp/wt-...` mux servers
#   are killed only when already orphaned under PID 1, because older test code
#   could not encode the worktree in the socket path.

set -euo pipefail

phase="${1:-cleanup}"
script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo_root="${AH_TEST_WORKTREE_ROOT:-}"
if [[ -z "$repo_root" ]]; then
  repo_root="$(cd "$script_dir/.." && pwd)"
fi
repo_hash="$(printf '%s' "$repo_root" | md5sum | cut -c1-8)"
test_target_root="${CARGO_TARGET_DIR:-$repo_root/target}"
case "$test_target_root" in
/* | [A-Za-z]:[/\\]*) ;;
*) test_target_root="$repo_root/$test_target_root" ;;
esac
suite_tmp_root="${AH_TEST_TMPDIR:-}"
suite_run_id="${AH_TEST_SUITE_RUN_ID:-}"
suite_owner_pid="${AH_TEST_SUITE_OWNER_PID:-}"
suite_owner_start_time="${AH_TEST_SUITE_OWNER_START_TIME:-}"
suite_registry_dir="${AH_TEST_SUITE_REGISTRY_DIR:-${CARGO_TARGET_DIR:-$repo_root/target}/test-runtime/test-suite-owners}"
cleanup_invocation_has_suite_identity=0
if [[ -n "$suite_run_id" || -n "$suite_owner_pid" || -n "$suite_owner_start_time" ]]; then
  cleanup_invocation_has_suite_identity=1
fi

suite_identity_is_complete() {
  local run_id="$1" owner_pid="$2" owner_start="$3"
  [[ "$run_id" =~ ^[A-Za-z0-9][A-Za-z0-9._-]{0,127}$ ]] || return 1
  [[ "$owner_pid" =~ ^[0-9]{1,10}$ && -n "$owner_start" ]] || return 1
  ((10#$owner_pid > 1 && 10#$owner_pid <= 2147483647)) || return 1

  # Linux records the kernel start-tick field. Rejecting any other spelling is
  # what keeps a malformed tuple from looking like a dead, reusable owner PID.
  # ps-only platforms use the human-readable `lstart` value instead.
  if [[ -d /proc/self ]]; then
    [[ "$owner_start" =~ ^[0-9]+$ ]]
  fi
}

cleanup_invocation_identity_is_valid() {
  [[ "$cleanup_invocation_has_suite_identity" == "0" ]] ||
    suite_identity_is_complete "$suite_run_id" "$suite_owner_pid" "$suite_owner_start_time"
}

process_start_identity() {
  local pid="$1" stat fields_after_comm
  if [[ -r "/proc/$pid/stat" ]]; then
    # Field 2 (`comm`) is parenthesized but may itself contain whitespace and
    # parentheses. Strip through the final `) ` delimiter before counting from
    # field 3 (`state`); whitespace-based parsing of the whole line can mistake
    # an attacker-controlled process name for the start-time field.
    stat="$(<"/proc/$pid/stat")" || return 1
    fields_after_comm=${stat##*) }
    [[ "$fields_after_comm" != "$stat" ]] || return 1
    set -- $fields_after_comm
    [[ "$#" -ge 20 ]] || return 1
    printf '%s\n' "${20}"
  else
    ps -o lstart= -p "$pid" 2>/dev/null | sed -e 's/^[[:space:]]*//' -e 's/[[:space:]]*$//'
  fi
}

owner_identity_is_live() {
  local owner_pid="$1" expected_start="$2" actual_start
  suite_identity_is_complete "owner" "$owner_pid" "$expected_start" || return 1
  kill -0 "$owner_pid" 2>/dev/null || return 1

  if [[ ! -r "/proc/$owner_pid/stat" ]]; then
    # `ps -o lstart` is only precise to one second on macOS. A PID can be
    # recycled inside that window, so matching it against the recorded value
    # could incorrectly authorize cleanup of a new live suite. Treat every
    # live PID as a live registration on platforms without /proc; stale records
    # are pruned once the PID no longer exists.
    return 0
  fi

  actual_start="$(process_start_identity "$owner_pid")" || return 1
  [[ -n "$actual_start" && "$actual_start" == "$expected_start" ]]
}

another_live_suite_is_registered() {
  local owner_file owner_id owner_pid owner_start
  [[ -n "$suite_registry_dir" && -d "$suite_registry_dir" ]] || return 1
  for owner_file in "$suite_registry_dir"/*; do
    [[ -f "$owner_file" ]] || continue
    owner_id=${owner_file##*/}
    [[ "$owner_id" == "$suite_run_id" || "$owner_id" == *.tmp-* ]] && continue
    {
      IFS= read -r owner_pid
      IFS= read -r owner_start
    } <"$owner_file" || continue
    if owner_identity_is_live "$owner_pid" "$owner_start"; then
      return 0
    fi
  done
  return 1
}

prune_stale_suite_registry() {
  local owner_file owner_id owner_pid owner_start temp_owner_pid
  [[ -n "$suite_registry_dir" && -d "$suite_registry_dir" ]] || return 0
  for owner_file in "$suite_registry_dir"/*; do
    [[ -f "$owner_file" ]] || continue
    owner_id=${owner_file##*/}
    [[ "$owner_id" == "$suite_run_id" ]] && continue
    owner_pid=""
    owner_start=""
    {
      IFS= read -r owner_pid
      IFS= read -r owner_start
    } <"$owner_file" || true
    if [[ "$owner_id" == *.tmp-* ]]; then
      # Registration writes this temporary record and atomically renames it.
      # A SIGKILL between those operations must not leak the temporary file,
      # but deleting an actively written record could make a live wrapper's
      # registration fail. Complete records use the same start-identity check
      # as final records; an incomplete record is retained only while the PID
      # encoded by run-test-suite.sh's temporary filename is still live.
      temp_owner_pid=${owner_id##*.tmp-}
      if owner_identity_is_live "$owner_pid" "$owner_start"; then
        continue
      fi
      if [[ -z "$owner_start" && "$temp_owner_pid" =~ ^[0-9]{1,10}$ ]] &&
        ((10#$temp_owner_pid > 1 && 10#$temp_owner_pid <= 2147483647)) &&
        kill -0 "$temp_owner_pid" 2>/dev/null; then
        continue
      fi
      rm -f -- "$owner_file"
      continue
    fi
    if ! owner_identity_is_live "$owner_pid" "$owner_start"; then
      rm -f -- "$owner_file"
    fi
  done
}

broad_worktree_cleanup_is_safe() {
  cleanup_invocation_identity_is_valid && ! another_live_suite_is_registered
}

read_proc_suite_identity() {
  local pid="$1" entry
  proc_suite_run_id=""
  proc_suite_owner_pid=""
  proc_suite_owner_start_time=""
  proc_suite_run_id_count=0
  proc_suite_owner_pid_count=0
  proc_suite_owner_start_time_count=0
  # `grep -z` hands Bash only the three identity entries. Looping over every
  # entry in Bash was the hottest line of a wrapper run: test processes inherit
  # the dev shell's environment (~190 KB, ~500 entries), and the scans of one
  # run of the wrapper-spawning checks iterated 157 000 entries on hms at load
  # ~220 (2026-10-30). Counting duplicates is unchanged: each entry is a record.
  while IFS= read -r -d '' entry; do
    case "$entry" in
    AH_TEST_SUITE_RUN_ID=*)
      proc_suite_run_id=${entry#*=}
      proc_suite_run_id_count=$((proc_suite_run_id_count + 1))
      ;;
    AH_TEST_SUITE_OWNER_PID=*)
      proc_suite_owner_pid=${entry#*=}
      proc_suite_owner_pid_count=$((proc_suite_owner_pid_count + 1))
      ;;
    AH_TEST_SUITE_OWNER_START_TIME=*)
      proc_suite_owner_start_time=${entry#*=}
      proc_suite_owner_start_time_count=$((proc_suite_owner_start_time_count + 1))
      ;;
    esac
  done < <(grep -z -a -E '^AH_TEST_SUITE_(RUN_ID|OWNER_PID|OWNER_START_TIME)=' \
    "/proc/$pid/environ" 2>/dev/null || true)
}

proc_suite_identity_is_marked() {
  [[ "$proc_suite_run_id_count" -gt 0 || "$proc_suite_owner_pid_count" -gt 0 ||
    "$proc_suite_owner_start_time_count" -gt 0 ]]
}

proc_suite_identity_is_complete() {
  [[ "$proc_suite_run_id_count" == "1" && "$proc_suite_owner_pid_count" == "1" &&
    "$proc_suite_owner_start_time_count" == "1" ]] &&
    suite_identity_is_complete \
      "$proc_suite_run_id" "$proc_suite_owner_pid" "$proc_suite_owner_start_time"
}

candidate_is_owned_by_cleanup_invocation() {
  local pid="$1" proc_source_row="$2" args="$3"
  cleanup_invocation_identity_is_valid || return 1

  if [[ "$proc_source_row" == "1" && -r "/proc/$pid/environ" ]]; then
    read_proc_suite_identity "$pid"
    if proc_suite_identity_is_complete &&
      [[ "$cleanup_invocation_has_suite_identity" == "1" &&
        "$proc_suite_run_id" == "$suite_run_id" &&
        "$proc_suite_owner_pid" == "$suite_owner_pid" &&
        "$proc_suite_owner_start_time" == "$suite_owner_start_time" ]]; then
      return 0
    fi
    if proc_suite_identity_is_marked; then
      # A live wrapper owns this process, including when this script was invoked
      # directly without a suite identity. A dead owner is stale and may be
      # reclaimed; PID reuse is excluded by the process start-time comparison.
      # Missing or malformed owner metadata is ambiguous, not proof of death:
      # environment sanitizers can preserve only part of the identity tuple.
      proc_suite_identity_is_complete || return 1
      ! owner_identity_is_live "$proc_suite_owner_pid" "$proc_suite_owner_start_time"
      return
    fi
  fi

  # AH_TEST_TMPDIR deliberately scopes direct cleanup to one exact run. A
  # wrapper-owned cleanup may also claim that namespace on ps-only platforms,
  # where another process's environment cannot be inspected. Only the runner's
  # exit phase may additionally reclaim stale worktree processes after the
  # registry proves it is the last owner; nested wrappers must therefore assign
  # distinct temp roots.
  if [[ -n "$suite_tmp_root" ]]; then
    if candidate_is_current_suite_process "$pid" "$proc_source_row" "$args"; then
      return 0
    fi
    if [[ "$phase" != "exit" || -z "$suite_run_id" ]]; then
      return 1
    fi
  fi

  # Unmarked processes may predate this protocol or may have deliberately
  # sanitized their environment. Only perform broad worktree cleanup when no
  # other live wrapper could own them.
  ! another_live_suite_is_registered
}

candidate_is_current_suite_process() {
  local pid="$1" proc_source_row="$2" args="$3"
  cleanup_invocation_identity_is_valid || return 1

  if [[ "$proc_source_row" == "1" && -r "/proc/$pid/environ" ]]; then
    read_proc_suite_identity "$pid"
    if [[ "$cleanup_invocation_has_suite_identity" == "1" ]]; then
      proc_suite_identity_is_complete &&
        [[ "$proc_suite_run_id" == "$suite_run_id" &&
          "$proc_suite_owner_pid" == "$suite_owner_pid" &&
          "$proc_suite_owner_start_time" == "$suite_owner_start_time" ]]
      return
    fi

    # Direct maintenance can intentionally target one exact run without a
    # wrapper identity. A process carrying any suite tuple is foreign; an
    # unmarked process still needs the exact temp-root path proof below.
    ! proc_suite_identity_is_marked && [[ -n "$suite_tmp_root" &&
      "$args" == *"$suite_tmp_root/"* ]]
    return
  fi

  # On platforms without /proc, the wrapper's unique current-run temp root is
  # the strongest available identity. Do not broaden this to a worktree hash:
  # that would claim a process from an older or concurrently running suite.
  [[ -n "$suite_tmp_root" && "$args" == *"$suite_tmp_root/"* ]]
}

emit_candidate_if_owned() {
  local pid="$1" proc_source_row="$2" args="$3"
  if candidate_is_owned_by_cleanup_invocation "$pid" "$proc_source_row" "$args"; then
    printf '%s\n' "$pid"
  fi
}

proc_source() {
  local comm_path pid comm ppid args key value

  # Reading every process command line through procps can block indefinitely
  # when an unrelated task is stuck in an uninterruptible kernel operation.
  # `/proc/<pid>/comm` is a small kernel-owned field, so narrow the scan to the
  # executable names that this cleanup routine can possibly own before reading
  # their command lines. Linux truncates `comm` to 15 bytes; keep the matching
  # names below in that representation.
  #
  # One `grep` reads every `comm` file and prints only the matching ones as
  # `/proc/<pid>/comm:<name>`. Reading ~2 000 of them in a Bash loop cost
  # 0.3-0.5s of CPU per scan, a wrapper run makes five scans (two at startup,
  # three at exit), and on hms at load ~300 (32 cores) that CPU time stretched
  # one `run-test-suite.sh true` to 8-9s, most of the budget of the
  # `run_test_suite_*` checks that start it three times. `-s` drops processes
  # that exit mid-scan; an unreadable `comm` was skipped before as well.
  local comm_matches=()
  mapfile -t comm_matches < <(
    grep -s -H -x -E \
      'ah|ah-rest-server|scripted-agent|amp|claude|codex|copilot|gemini|llm-api-proxy|ah-fs-snapshot.*|agentharborfs-daemon|node|wezterm-mux-ser' \
      /proc/[0-9]*/comm
  )
  for comm_path in "${comm_matches[@]}"; do
    comm_path=${comm_path%%/comm:*}
    pid=${comm_path#/proc/}
    [[ "$pid" == "$$" ]] && continue

    # A process matched by the `grep` above may exit before this read; the
    # braces make the failed redirection itself quiet, not just the loop.
    ppid=""
    {
      while read -r key value _; do
        if [[ "$key" == "PPid:" ]]; then
          ppid="$value"
          break
        fi
      done <"/proc/$pid/status"
    } 2>/dev/null || true
    [[ -n "$ppid" ]] || continue

    # Keep one physical output line per process. Arguments may legally contain
    # newlines, tabs, or carriage returns; passing those through would let one
    # process inject a second apparent PID into the scanner's line protocol.
    if ! args="$(tr '\000\n\r\t' '    ' <"/proc/$pid/cmdline" 2>/dev/null)"; then
      continue
    fi
    args=${args% }
    [[ -n "$args" ]] || continue

    # Mark kernel-derived rows so daemon ownership can be revalidated from the
    # current NUL-delimited argv and environment immediately before signalling.
    printf '%s %s AH_TEST_CLEANUP_PROC_SOURCE=1 %s\n' "$pid" "$ppid" "$args"
  done
}

ps_source() {
  if [[ -n "${AH_TEST_CLEANUP_PS_FIXTURE:-}" ]]; then
    if [[ -x "$AH_TEST_CLEANUP_PS_FIXTURE" ]]; then
      "$AH_TEST_CLEANUP_PS_FIXTURE"
    else
      cat "$AH_TEST_CLEANUP_PS_FIXTURE"
    fi
  elif [[ -d /proc/self ]]; then
    proc_source
  else
    ps -axo pid=,ppid=,args=
  fi
}

test_namespace_for_value() {
  local value="$1" prefix remainder run_component
  [[ "$value" == /* ]] || return 1
  case "/$value/" in
  *"/../"* | *"/./"*) return 1 ;;
  esac
  [[ "$value" == *"/.aht-${repo_hash}/run-"* ]] || return 1
  prefix=${value%%"/.aht-${repo_hash}/run-"*}
  remainder=${value#*"/.aht-${repo_hash}/run-"}
  [[ "$remainder" == */* ]] || return 1
  run_component=${remainder%%/*}
  [[ -n "$run_component" ]] || return 1
  printf '%s/.aht-%s/run-%s\n' "$prefix" "$repo_hash" "$run_component"
}

count_exact_option() {
  local remainder=" $1 " needle=" $2 " count=0
  while [[ "$remainder" == *"$needle"* ]]; do
    remainder=${remainder#*"$needle"}
    count=$((count + 1))
  done
  printf '%s\n' "$count"
}

has_daemon_root_prefix() {
  local args="$1" executable="$2" prefix root_args cursor
  local tokens=()
  prefix=${args%%" daemon serve --daemon-child"*}
  [[ "$prefix" != "$args" ]] || return 1
  root_args=${prefix#"$executable"}
  [[ "$root_args" != "$prefix" ]] || return 1

  # Unlike /proc, ps does not preserve argv boundaries. Tokenize only the
  # pre-subcommand prefix and fail closed when a value containing whitespace is
  # ambiguous. Ownership paths after the subcommand retain their full spelling.
  read -r -a tokens <<<"$root_args"
  cursor=0
  while [[ "$cursor" -lt "${#tokens[@]}" ]]; do
    case "${tokens[cursor]}" in
    --non-interactive | --json)
      cursor=$((cursor + 1))
      ;;
    --config | --log-level | --log-format | --log-dir | --log-file | --repo | --fs-snapshots | --static-syscall-interception-method | --ah-lib | --ah-lib-overlay)
      [[ $((cursor + 1)) -lt ${#tokens[@]} ]] || return 1
      cursor=$((cursor + 2))
      ;;
    --config=* | --log-level=* | --log-format=* | --log-dir=* | --log-file=* | --repo=* | --fs-snapshots=* | --static-syscall-interception-method=* | --ah-lib=* | --ah-lib-overlay=*)
      cursor=$((cursor + 1))
      ;;
    --experimental-features)
      cursor=$((cursor + 1))
      [[ "$cursor" -lt "${#tokens[@]}" ]] || return 1
      while [[ "$cursor" -lt "${#tokens[@]}" && "${tokens[cursor]}" != --* ]]; do
        cursor=$((cursor + 1))
      done
      ;;
    --experimental-features=*)
      cursor=$((cursor + 1))
      ;;
    *) return 1 ;;
    esac
  done
}

option_test_namespace() {
  local args="$1" option="$2" value
  [[ "$args" == *" $option "* ]] || return 1
  value=${args#*" $option "}
  value=${value%% --*}
  test_namespace_for_value "$value"
}

is_owned_daemon_child() {
  local args="$1" executable pid_count control_count task_manager_count recordings_count no_recording_count
  executable=${args%% *}
  [[ "$executable" == "ah" || "$executable" == */ah ]] || return 1
  if [[ "$args" != *" daemon serve --daemon-child" &&
    "$args" != *" daemon serve --daemon-child "* ]]; then
    return 1
  fi
  has_daemon_root_prefix "$args" "$executable" || return 1

  # The flattened macOS fallback cannot safely reconcile mixed `--opt value`
  # and `--opt=value` spellings. Fail closed instead of overlooking an option
  # that may redirect the live daemon outside the test namespace.
  if [[ "$args" == *" --pid-file="* || "$args" == *" --control-sock="* ||
    "$args" == *" --task-manager-sock="* || "$args" == *" --recordings-dir="* ]]; then
    return 1
  fi

  pid_count=$(count_exact_option "$args" "--pid-file")
  control_count=$(count_exact_option "$args" "--control-sock")
  task_manager_count=$(count_exact_option "$args" "--task-manager-sock")
  recordings_count=$(count_exact_option "$args" "--recordings-dir")
  no_recording_count=$(count_exact_option "$args" "--no-recording")
  [[ "$pid_count" == "1" && "$control_count" == "1" ]] || return 1
  [[ "$task_manager_count" -le 1 && "$recordings_count" -le 1 && "$no_recording_count" -le 1 ]] || return 1
  if [[ "$no_recording_count" == "1" &&
    ("$task_manager_count" != "0" || "$recordings_count" != "0") ]]; then
    return 1
  fi

  # A cached binary is shared by every worktree and can also be a developer's
  # active daemon. Require a complete tuple rooted in one exact test run;
  # mixing paths from several runs is not proof of ownership. This parser is
  # used for macOS ps output and test fixtures; Linux uses the exact argv parser
  # below and additionally verifies the inherited worktree environment.
  local pid_namespace control_namespace option_namespace recording_owned=0
  pid_namespace="$(option_test_namespace "$args" "--pid-file")" || return 1
  control_namespace="$(option_test_namespace "$args" "--control-sock")" || return 1
  [[ "$pid_namespace" == "$control_namespace" ]] || return 1

  if [[ "$args" == *" --task-manager-sock "* ]]; then
    option_namespace="$(option_test_namespace "$args" "--task-manager-sock")" || return 1
    [[ "$option_namespace" == "$pid_namespace" ]] || return 1
    recording_owned=1
  fi
  if [[ "$args" == *" --recordings-dir "* ]]; then
    option_namespace="$(option_test_namespace "$args" "--recordings-dir")" || return 1
    [[ "$option_namespace" == "$pid_namespace" ]] || return 1
    recording_owned=1
  fi
  if [[ "$args" == *" --no-recording" || "$args" == *" --no-recording "* ]]; then
    recording_owned=1
  fi
  [[ "$recording_owned" == "1" ]] || return 1
}

is_owned_proc_daemon_child() {
  local pid="$1" arg env_entry executable
  local argv=()
  # One `mapfile` instead of a Bash loop per argument (see
  # read_proc_suite_identity). It tolerates a process that is gone.
  [[ -r "/proc/$pid/cmdline" ]] || return 1
  mapfile -d '' -t argv <"/proc/$pid/cmdline" 2>/dev/null || return 1
  [[ "${#argv[@]}" -gt 0 ]] || return 1

  executable=${argv[0]}
  [[ "$executable" == "ah" || "$executable" == */ah ]] || return 1

  local daemon_index=-1 index
  for ((index = 0; index + 2 < ${#argv[@]}; index++)); do
    if [[ "${argv[index]}" == "daemon" && "${argv[index + 1]}" == "serve" &&
      "${argv[index + 2]}" == "--daemon-child" ]]; then
      daemon_index=$index
      break
    fi
  done
  [[ "$daemon_index" -ge 1 ]] || return 1

  # Prove that `daemon` is the root subcommand, not three positional values in
  # an unrelated command. Only root-level options accepted by ah may precede it.
  local cursor=1
  while [[ "$cursor" -lt "$daemon_index" ]]; do
    case "${argv[cursor]}" in
    --self-digest | --non-interactive | --json)
      cursor=$((cursor + 1))
      ;;
    --config | --log-level | --log-format | --log-dir | --log-file | --repo | --fs-snapshots | --static-syscall-interception-method | --ah-lib | --ah-lib-overlay)
      [[ $((cursor + 1)) -lt "$daemon_index" ]] || return 1
      cursor=$((cursor + 2))
      ;;
    --config=* | --log-level=* | --log-format=* | --log-dir=* | --log-file=* | --repo=* | --fs-snapshots=* | --static-syscall-interception-method=* | --ah-lib=* | --ah-lib-overlay=*)
      cursor=$((cursor + 1))
      ;;
    --experimental-features)
      cursor=$((cursor + 1))
      [[ "$cursor" -lt "$daemon_index" ]] || return 1
      while [[ "$cursor" -lt "$daemon_index" && "${argv[cursor]}" != --* ]]; do
        cursor=$((cursor + 1))
      done
      ;;
    --experimental-features=*)
      cursor=$((cursor + 1))
      ;;
    *) return 1 ;;
    esac
  done
  [[ "$cursor" == "$daemon_index" ]] || return 1

  local pid_namespace="" control_namespace="" option_namespace recording_owned=0
  local pid_count=0 control_count=0 task_manager_count=0 recordings_count=0 no_recording_count=0
  for ((index = daemon_index + 3; index < ${#argv[@]}; index++)); do
    case "${argv[index]}" in
    --pid-file=* | --control-sock=* | --task-manager-sock=* | --recordings-dir=*)
      return 1
      ;;
    --pid-file | --control-sock | --task-manager-sock | --recordings-dir)
      [[ $((index + 1)) -lt ${#argv[@]} ]] || return 1
      arg=${argv[index]}
      index=$((index + 1))
      option_namespace="$(test_namespace_for_value "${argv[index]}")" || return 1
      case "$arg" in
      --pid-file)
        pid_count=$((pid_count + 1))
        pid_namespace=$option_namespace
        ;;
      --control-sock)
        control_count=$((control_count + 1))
        control_namespace=$option_namespace
        ;;
      --task-manager-sock | --recordings-dir)
        if [[ "$arg" == "--task-manager-sock" ]]; then
          task_manager_count=$((task_manager_count + 1))
        else
          recordings_count=$((recordings_count + 1))
        fi
        if [[ -n "$pid_namespace" && "$option_namespace" != "$pid_namespace" ]]; then
          return 1
        fi
        recording_owned=1
        ;;
      esac
      ;;
    --no-recording)
      no_recording_count=$((no_recording_count + 1))
      recording_owned=1
      ;;
    --)
      return 1
      ;;
    esac
  done

  [[ "$pid_count" == "1" && "$control_count" == "1" ]] || return 1
  [[ "$task_manager_count" -le 1 && "$recordings_count" -le 1 && "$no_recording_count" -le 1 ]] || return 1
  if [[ "$no_recording_count" == "1" &&
    ("$task_manager_count" != "0" || "$recordings_count" != "0") ]]; then
    return 1
  fi
  [[ -n "$pid_namespace" && "$pid_namespace" == "$control_namespace" ]] || return 1

  # Recording options can precede --pid-file, so validate their namespaces in
  # a second exact-token pass once the canonical run namespace is known.
  for ((index = daemon_index + 3; index < ${#argv[@]}; index++)); do
    case "${argv[index]}" in
    --task-manager-sock | --recordings-dir)
      [[ $((index + 1)) -lt ${#argv[@]} ]] || return 1
      index=$((index + 1))
      option_namespace="$(test_namespace_for_value "${argv[index]}")" || return 1
      [[ "$option_namespace" == "$pid_namespace" ]] || return 1
      ;;
    esac
  done
  [[ "$recording_owned" == "1" ]] || return 1

  # An exact, whole-record match, read in bulk (see read_proc_suite_identity).
  # `grep` would split a pattern at a newline, so such a root is compared in
  # Bash as before.
  if [[ "$repo_root" != *$'\n'* ]]; then
    grep -z -a -q -x -F -e "AH_TEST_WORKTREE_ROOT=$repo_root" "/proc/$pid/environ" 2>/dev/null
    return
  fi
  local env_entry
  while IFS= read -r -d '' env_entry; do
    if [[ "$env_entry" == "AH_TEST_WORKTREE_ROOT=$repo_root" ]]; then
      return 0
    fi
  done <"/proc/$pid/environ" 2>/dev/null || true
  return 1
}

is_private_loop_namespace_helper() {
  local args="$1" helper
  for helper in ah-rest-server scripted-agent amp claude codex copilot gemini; do
    if [[ "$args" == *"/.aht-${repo_hash}/run-"*"/bin/$helper" ||
      "$args" == *"/.aht-${repo_hash}/run-"*"/bin/$helper "* ||
      "$args" == *"/.aht-${repo_hash}/run-"*"/rest-server-bin/$helper" ||
      "$args" == *"/.aht-${repo_hash}/run-"*"/rest-server-bin/$helper "* ]]; then
      return 0
    fi
  done
  return 1
}

collect_test_pids() {
  local pid ppid args socket_path socket_dir proc_source_row
  while read -r pid ppid args; do
    [[ -z "${pid:-}" ]] && continue
    [[ "$pid" =~ ^[0-9]+$ && "$ppid" =~ ^[0-9]+$ ]] || continue
    ((10#$pid > 1)) || continue
    [[ "$pid" == "$$" ]] && continue

    proc_source_row=0
    if [[ "$args" == AH_TEST_CLEANUP_PROC_SOURCE=1\ * ]]; then
      proc_source_row=1
      args=${args#* }
    fi

    if [[ "$args" == *"$repo_root"* && "$args" == *"llm-api-proxy test-server"* ]]; then
      emit_candidate_if_owned "$pid" "$proc_source_row" "$args"
      continue
    fi

    # Every process in this narrow comm set that carries the exact current
    # wrapper identity is owned by this test run. This catches detached helper
    # executables such as `ah-rest-server` whose argv has no namespace path.
    if [[ "$proc_source_row" == "1" ]] &&
      candidate_is_current_suite_process "$pid" "$proc_source_row" "$args"; then
      emit_candidate_if_owned "$pid" "$proc_source_row" "$args"
      continue
    fi

    # Linux can prove the exact wrapper run from the process environment.
    # Once that tuple matches, every `ah` launched from this suite's configured
    # artifact root is owned, including recorders whose test parent was killed
    # by nextest before Rust Drop could walk the descendant tree.
    # ps-only platforms cannot inspect the suite tuple. A recorder is still
    # attributable when both its cached executable and one of its repository /
    # recording arguments name this worktree's private test-run namespace.
    if [[ "$args" == "$test_target_root"/*"/ah agent record "* &&
      "$args" == *"/.aht-${repo_hash}/run-"* ]]; then
      emit_candidate_if_owned "$pid" "$proc_source_row" "$args"
      continue
    fi

    # A command a test started through a shell, left behind when nextest
    # SIGKILLs the cell: `ah-test-process-tree` tears its tree down in `Drop`
    # and from its termination-signal handler, and SIGKILL runs neither. When
    # the script's work is a shell builtin the shell itself is the long-lived
    # process -- `ah-agents`' anti-halting fixture rewrites 64 KiB with
    # `printf` in a loop -- so there is no inner program to recognise, only
    # the private test-run namespace the script writes into, which is the
    # same ownership proof the arms above rely on.
    #
    # Two of those loops ran 47 h and 24 h on one m3 runner, a core each,
    # through every suite that followed them, because no arm here described a
    # plain shell. The crate's environment marker cannot stand in for this
    # match on macOS: the kernel redacts the environment in KERN_PROCARGS2
    # for an Apple platform binary and `/bin/sh` is one, so a `ps -E -ww -p`
    # of either orphan printed 116 characters of argv and no environment at
    # all -- not even for root -- while a nix-store `sleep` in the same scan
    # printed 2913 characters including its marker.
    if [[ "$args" == "/bin/sh -c "* && "$args" == *"/.aht-${repo_hash}/run-"* ]]; then
      emit_candidate_if_owned "$pid" "$proc_source_row" "$args"
      continue
    fi

    # Loop-mode provider shims and the private standalone REST-server image live
    # below a unique worktree-hashed test root. They can remain blocked or
    # reparented if nextest terminates their Rust owner; retain that exact temp
    # root proof on ps-only platforms and revalidate the suite tuple from /proc
    # on Linux before every signal.
    if is_private_loop_namespace_helper "$args"; then
      emit_candidate_if_owned "$pid" "$proc_source_row" "$args"
      continue
    fi

    if [[ "$proc_source_row" == "1" ]] && is_owned_proc_daemon_child "$pid"; then
      emit_candidate_if_owned "$pid" "$proc_source_row" "$args"
      continue
    fi
    if [[ "$proc_source_row" == "0" ]] && is_owned_daemon_child "$args"; then
      emit_candidate_if_owned "$pid" "$proc_source_row" "$args"
      continue
    fi

    # Quoted literal segments are intentionally interleaved with glob segments.
    # shellcheck disable=SC2027
    # `just test-*` may place artifacts in the shared CARGO_TARGET_DIR cache
    # instead of `<worktree>/target`. The private log path remains the
    # ownership-bearing half of this match; accepting the configured artifact
    # root ensures a nextest timeout cannot strand a detached modern daemon.
    if [[ "$args" == "$repo_root"/target/*"/ah --log-file "$repo_root"/target/test-logs/"*" server start "* ]]; then
      emit_candidate_if_owned "$pid" "$proc_source_row" "$args"
      continue
    fi
    if [[ "$args" == "$test_target_root"/*"/ah --log-file "$repo_root"/target/test-logs/"*" server start "* ]]; then
      emit_candidate_if_owned "$pid" "$proc_source_row" "$args"
      continue
    fi

    if [[ "$args" == "$repo_root"/target/*"/ah --log-file "*"/.aht-${repo_hash}/run-"*" server start "* ]]; then
      emit_candidate_if_owned "$pid" "$proc_source_row" "$args"
      continue
    fi
    if [[ "$args" == "$test_target_root"/*"/ah --log-file "*"/.aht-${repo_hash}/run-"*" server start "* ]]; then
      emit_candidate_if_owned "$pid" "$proc_source_row" "$args"
      continue
    fi

    # Native-TUI tests launch `ah agent record` from this worktree and place
    # recordings beneath the wrapper's worktree-hashed temp root. If nextest is
    # interrupted, the recorder and its agent child can be reparented to the
    # user service manager and survive indefinitely. Match both the worktree
    # binary and temp hash so cleanup cannot touch a developer recording or a
    # concurrently tested worktree.
    if [[ "$args" == "$repo_root"/target/*"/ah agent record --out-file "*"/.aht-${repo_hash}/run-"* ]]; then
      emit_candidate_if_owned "$pid" "$proc_source_row" "$args"
      continue
    fi

    # The unified recording/replay tests launch the TypeScript loop driver.
    # If nextest is interrupted, Node can outlive the Rust test process and
    # keep its REST task and workspace alive. Require both this worktree's
    # built entry point and its hashed test temp root before claiming it.
    if [[ "$args" == *"$repo_root/packages/loop-driver/dist/cli.js run "* &&
      "$args" == *"/.aht-${repo_hash}/run-"* ]]; then
      emit_candidate_if_owned "$pid" "$proc_source_row" "$args"
      continue
    fi

    if [[ "$args" == *"/.aht-${repo_hash}/run-"* &&
      "$args" == *"/external-installed-roots/"*"/bin/ah daemon serve --daemon-child --upgrade-from "* ]]; then
      emit_candidate_if_owned "$pid" "$proc_source_row" "$args"
      continue
    fi

    if [[ "$args" == "$repo_root"/target/*"/ah-fs-snapshots-daemon "* ]]; then
      # A worktree's development daemon uses the same target binary as tests,
      # so the executable path alone is not evidence of test ownership. Test
      # daemons either log below target/test-logs, use the hashed test temp
      # root, or carry the marker written by the overlay test auto-spawner.
      if [[ "$args" == *" --log-dir $repo_root/target/test-logs/"* ||
        "$args" == *" --log-dir target/test-logs/"* ||
        "$args" == *"/.aht-${repo_hash}/run-"* ]]; then
        emit_candidate_if_owned "$pid" "$proc_source_row" "$args"
        continue
      fi

      socket_path=""
      if [[ "$args" =~ (^|[[:space:]])--socket-path[[:space:]]+([^[:space:]]+) ]]; then
        socket_path="${BASH_REMATCH[2]}"
      fi
      if [[ -n "$socket_path" ]]; then
        socket_dir="$(dirname "$socket_path")"
        if [[ -e "$socket_dir/.auto-spawned-by-test-harness" ]]; then
          emit_candidate_if_owned "$pid" "$proc_source_row" "$args"
        fi
      fi
      continue
    fi

    if [[ "$args" == *"agentharborfs-daemon /tmp/ah-afs-interpose-"* &&
      "$args" == *" --log-dir /tmp/sandbox-workspace-agentharborfs-linux-"* ]]; then
      emit_candidate_if_owned "$pid" "$proc_source_row" "$args"
      continue
    fi

    if [[ "$args" == *"wezterm-mux-server --config unix_domains ="* &&
      "$args" == *"socket_path = '$repo_root/target/test-runtime/wezterm/"*"/srv.sock'"* ]]; then
      emit_candidate_if_owned "$pid" "$proc_source_row" "$args"
      continue
    fi

    if [[ "$ppid" == "1" &&
      "$args" == *"wezterm-mux-server --config unix_domains ="* &&
      "$args" == *"socket_path = '/tmp/wt-"*"/srv.sock'"* ]]; then
      emit_candidate_if_owned "$pid" "$proc_source_row" "$args"
    fi
  done < <(ps_source)
}

collect_unique_test_pids() {
  collect_test_pids | sort -nu
}

intersect_pids() {
  local candidate_list=" $1 " allowed
  shift
  for allowed in "$@"; do
    if [[ "$candidate_list" == *" $allowed "* ]]; then
      printf '%s\n' "$allowed"
    fi
  done
}

revalidate_test_pids() {
  local requested=("$@") current=()
  mapfile -t current < <(collect_unique_test_pids)
  if [[ "${#current[@]}" -eq 0 || "${#requested[@]}" -eq 0 ]]; then
    return 0
  fi
  intersect_pids "${current[*]}" "${requested[@]}"
}

send_signal() {
  local signal="$1"
  shift
  [[ "$#" -gt 0 ]] || return 0
  if [[ -n "${AH_TEST_CLEANUP_SIGNAL_HOOK:-}" ]]; then
    "$AH_TEST_CLEANUP_SIGNAL_HOOK" "$signal" "$@"
  else
    kill "-$signal" "$@" 2>/dev/null || true
  fi
}

cleanup_test_processes_bounded() {
  local max_generations="${AH_TEST_CLEANUP_MAX_GENERATIONS:-8}"
  local term_grace="${AH_TEST_CLEANUP_TERM_GRACE_SECONDS:-0.3}"
  local settle="${AH_TEST_CLEANUP_SETTLE_SECONDS:-0.05}"
  local required_empty_scans=2
  [[ "$phase" == "exit" ]] && required_empty_scans=3

  if [[ ! "$max_generations" =~ ^[1-9][0-9]*$ ]]; then
    echo "ERROR: AH_TEST_CLEANUP_MAX_GENERATIONS must be a positive integer" >&2
    return 2
  fi

  local generation=0 empty_scans=0
  local candidates=() term_targets=() after_term=() survivors=() kill_targets=() remaining=()
  while [[ "$generation" -lt "$max_generations" ]]; do
    mapfile -t candidates < <(collect_unique_test_pids)
    if [[ "${#candidates[@]}" -eq 0 ]]; then
      empty_scans=$((empty_scans + 1))
      if [[ "$empty_scans" -ge "$required_empty_scans" ]]; then
        return 0
      fi
      sleep "$settle"
      continue
    fi

    empty_scans=0
    generation=$((generation + 1))
    echo "Cleaning stale Agent Harbor test processes during ${phase}: ${candidates[*]}" >&2
    if [[ "${AH_TEST_CLEANUP_DRY_RUN:-0}" == "1" ]]; then
      return 0
    fi

    # Re-read ownership immediately before every signal. A PID from the first
    # scan may have exited and been reused by an unrelated process meanwhile.
    mapfile -t term_targets < <(revalidate_test_pids "${candidates[@]}")
    send_signal TERM "${term_targets[@]}"
    sleep "$term_grace"

    # Only escalate members of the generation that received TERM. A child that
    # appeared during the grace period receives its own TERM on the next pass.
    mapfile -t after_term < <(collect_unique_test_pids)
    mapfile -t survivors < <(intersect_pids "${after_term[*]}" "${term_targets[@]}")
    mapfile -t kill_targets < <(revalidate_test_pids "${survivors[@]}")
    send_signal KILL "${kill_targets[@]}"
    sleep "$settle"
  done

  mapfile -t remaining < <(collect_unique_test_pids)
  if [[ "${#remaining[@]}" -gt 0 ]]; then
    echo "ERROR: Agent Harbor test processes survived ${max_generations} cleanup generations during ${phase}: ${remaining[*]}" >&2
    return 1
  fi
}

# ── Windows: release worktree-owned binaries that block the next build ────
#
# Everything above walks `/proc`, which on an MSYS shell does not see
# Windows-native processes at all — so on Windows this script used to be a
# no-op and stale test daemons survived every run.
#
# That is not cosmetic. Windows refuses to replace a RUNNING executable, so a
# single `agentharborfs-winfsp-host.exe` left over from an earlier AgentHarborFS test run
# makes the very next `just test-rust` die during `build-rust-test-binaries`:
#
#     error: failed to remove file `target\debug\agentharborfs-winfsp-host.exe`
#     Access is denied. (os error 5)
#
# which reads like a product failure but is pure leftover state.
#
# Killing these is safe: the AgentHarborFS Windows tests lazy auto-spawn a host when
# none is running (`resolve_agentharborfs_control_path` in
# crates/ah-cli/tests/sandbox_workspace_agentharborfs_windows.rs), exactly like the
# Linux `ensure_test_agentharborfs_daemon` pattern — so a host removed here is
# recreated on demand by whichever test needs it.
#
# Scoping matches the rest of this script's conservatism: broad stale cleanup
# requires this to be the last live worktree wrapper. A current run can also
# reclaim cached `ah.exe`, private REST servers, and copied provider shims, but
# only when their command/image path is inside this wrapper's exact temp root.
cleanup_windows_worktree_binaries() {
  case "$(uname -s 2>/dev/null || echo unknown)" in
  MINGW* | MSYS* | CYGWIN*) ;;
  *) return 0 ;;
  esac
  command -v powershell.exe >/dev/null 2>&1 || return 0
  [[ "${AH_TEST_CLEANUP_DRY_RUN:-0}" == "1" ]] && return 0

  # Native (backslash) spelling of the worktree root for the path comparison.
  local win_root win_target_root win_test_tmp broad_safe=0
  win_root="$(cygpath -w "$repo_root" 2>/dev/null || printf '%s' "$repo_root")"
  win_target_root="$(cygpath -w "$test_target_root" 2>/dev/null || printf '%s' "$test_target_root")"
  win_test_tmp="$(cygpath -w "$suite_tmp_root" 2>/dev/null || printf '%s' "$suite_tmp_root")"
  if broad_worktree_cleanup_is_safe; then
    broad_safe=1
  fi

  # The single-quoted program is PowerShell source; Bash must not expand it.
  # shellcheck disable=SC2016
  AH_CLEANUP_WIN_ROOT="$win_root" \
    AH_CLEANUP_WIN_TARGET_ROOT="$win_target_root" \
    AH_CLEANUP_WIN_TEST_TMP="$win_test_tmp" \
    AH_CLEANUP_WIN_TEST_RUN_MARKER=".aht-${repo_hash}" \
    AH_CLEANUP_WIN_BROAD_SAFE="$broad_safe" \
    powershell.exe -NoProfile -NonInteractive \
    -Command '
      $root = $env:AH_CLEANUP_WIN_ROOT
      if (-not $root) { exit 0 }
      $targetRoot = $env:AH_CLEANUP_WIN_TARGET_ROOT
      $testTmp = $env:AH_CLEANUP_WIN_TEST_TMP
      $testRunMarker = $env:AH_CLEANUP_WIN_TEST_RUN_MARKER
      $broadSafe = $env:AH_CLEANUP_WIN_BROAD_SAFE -eq "1"
      $comparison = [System.StringComparison]::OrdinalIgnoreCase
      $helperNames = @("ah-rest-server","scripted-agent","amp","claude","codex","copilot","gemini")
      $names = @("agentharborfs-winfsp-host","agentharborfs-daemon","ah","mock_server","ah-admin-api") + $helperNames

      function Test-PathWithin($candidate, $boundary) {
        if (-not $candidate -or -not $boundary) { return $false }
        $trimmed = $boundary.TrimEnd([char[]]@(92, 47))
        if (-not $trimmed) { return $false }
        return $candidate.Equals($trimmed, $comparison) -or
          $candidate.StartsWith($trimmed + [char]92, $comparison) -or
          $candidate.StartsWith($trimmed + [char]47, $comparison)
      }

      function Test-CommandContainsRoot($commandLine, $boundary) {
        if (-not $commandLine -or -not $boundary) { return $false }
        $trimmed = $boundary.TrimEnd([char[]]@(92, 47))
        if (-not $trimmed) { return $false }
        return $commandLine.IndexOf($trimmed + [char]92, $comparison) -ge 0 -or
          $commandLine.IndexOf($trimmed + [char]47, $comparison) -ge 0
      }

      function Test-ContainsWorktreeTestRun($value) {
        if (-not $value -or -not $testRunMarker) { return $false }
        $normalized = $value.Replace([char]47, [char]92)
        $needle = ([string][char]92) + $testRunMarker + [char]92 + "run-"
        return $normalized.IndexOf($needle, $comparison) -ge 0
      }

      function Test-OwnedProcess($process) {
        if (-not $process.ExecutablePath) { return $false }
        $name = [System.IO.Path]::GetFileNameWithoutExtension($process.Name)
        if (-not ($names -contains $name)) { return $false }
        $broadOwned = $broadSafe -and (Test-PathWithin $process.ExecutablePath $root)
        $currentAh = $name -eq "ah" -and $targetRoot -and $testTmp -and
          (Test-PathWithin $process.ExecutablePath $targetRoot) -and
          (Test-CommandContainsRoot $process.CommandLine $testTmp)
        $currentHelper = ($helperNames -contains $name) -and $testTmp -and
          (Test-PathWithin $process.ExecutablePath $testTmp)
        # Startup cleanup runs before AH_TEST_TMPDIR is assigned. If the prior
        # wrapper was hard-killed, reclaim its cached ah process and private
        # helpers by the worktree-hashed run component, but only after the Bash
        # registry check proved that no other suite for this worktree is live.
        $staleCachedAh = $broadSafe -and $name -eq "ah" -and $targetRoot -and
          (Test-PathWithin $process.ExecutablePath $targetRoot) -and
          (Test-ContainsWorktreeTestRun $process.CommandLine)
        $staleHelper = $broadSafe -and ($helperNames -contains $name) -and
          (Test-ContainsWorktreeTestRun $process.ExecutablePath)
        # An AgentHarborFS WinFsp host is per-user and outlives the test that
        # started it (the sandbox tests make it permanent on purpose; nothing
        # stops it but process termination). The suite points LOCALAPPDATA
        # into its temp root, so a host serving a mount there belongs to this
        # run; and with an external CARGO_TARGET_DIR a stale one is recognised
        # by its executable under the target root of this worktree.
        $isHost = $name -eq "agentharborfs-winfsp-host"
        $currentHost = $isHost -and $testTmp -and
          (Test-CommandContainsRoot $process.CommandLine $testTmp)
        $staleTargetHost = $broadSafe -and $isHost -and $targetRoot -and
          (Test-PathWithin $process.ExecutablePath $targetRoot)
        return $broadOwned -or $currentAh -or $currentHelper -or
          $staleCachedAh -or $staleHelper -or $currentHost -or $staleTargetHost
      }

      function Get-OwnedProcesses {
        return @(Get-CimInstance Win32_Process -ErrorAction SilentlyContinue |
          Where-Object { Test-OwnedProcess $_ })
      }

      $generation = 0
      $emptyScans = 0
      while ($generation -lt 8 -and $emptyScans -lt 3) {
        $owned = @(Get-OwnedProcesses)
        if ($owned.Count -eq 0) {
          $emptyScans += 1
          Start-Sleep -Milliseconds 50
          continue
        }
        $emptyScans = 0
        $generation += 1
        foreach ($candidate in $owned) {
          $current = Get-CimInstance Win32_Process -Filter "ProcessId = $($candidate.ProcessId)" -ErrorAction SilentlyContinue |
            Select-Object -First 1
          if ($current -and $current.CreationDate -eq $candidate.CreationDate -and
            (Test-OwnedProcess $current)) {
            Stop-Process -Id $current.ProcessId -Force -ErrorAction SilentlyContinue
          }
        }
        Start-Sleep -Milliseconds 50
      }
      if (@(Get-OwnedProcesses).Count -gt 0) { exit 1 }
      exit 0
    ' >/dev/null 2>&1 || true
}

prune_stale_suite_registry
cleanup_test_processes_bounded
cleanup_windows_worktree_binaries

if [[ "${AH_TEST_CLEANUP_DRY_RUN:-0}" != "1" ]] && broad_worktree_cleanup_is_safe; then
  rm -rf "$repo_root/target/test-runtime/wezterm" 2>/dev/null || true
fi
