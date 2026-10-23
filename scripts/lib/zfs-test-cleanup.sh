#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Exact, test-only ZFS residue cleanup helpers. Callers must pass configured
# test roots; these functions never infer production ownership from names.

run_test_zfs_privileged() {
  if [ "${AH_ZFS_TEST_CLEANUP_NO_SUDO:-0}" = "1" ]; then
    zfs "$@"
  else
    sudo zfs "$@"
  fi
}

# Name who is holding a test dataset, for the "could not remove" report.
#
# WHY THIS EXISTS
#   `zfs destroy` answers EBUSY without saying what holds the dataset, and the
#   two causes that actually occur here look identical in the output:
#
#     1. a sibling worktree's `ah-fs-snapshots-daemon` is serving the shared
#        tree (issues/2026-10-23-a-clean-restart-in-one-worktree-destroys-
#        the-zfs-test-tree-every-other-worktree-is-using.org), and
#     2. a leaked test process still has the dataset mounted in a mount
#        namespace of its own -- measured on gpu-server-002 on 2026-10-23
#        with no daemon running anywhere on the host: two
#        `agent-harbor-sandbox-setup` processes and their busy-wait children,
#        orphaned since the previous day, held `AH_test_zfs/test_dataset`
#        read-only. Killing them cleared the EBUSY.
#
#   Without this report the reader sees only "could not remove" and reaches
#   for the previous failure they remember -- on that host the permission bug
#   fixed in 78173518026 produced a message in the same place, so the
#   identical-looking line read as a regression of it for half an hour.
#
#   `/proc/<pid>/mounts` is only readable for a process you can ptrace, so an
#   unprivileged scan reports *no holder at all* for a root-owned or
#   user-namespaced one. That is why this escalates, and why it says so when
#   it could not. `sudo -n` keeps it from blocking on a password prompt on a
#   host without passwordless sudo: a diagnostic may not turn a cleanup
#   failure into a hang.
#
#   Everything here is best-effort and read-only, and it must never change the
#   exit status of the cleanup it is explaining.
report_zfs_test_dataset_holders() {
  local dataset="$1"
  local sudo_prefix=() found=0 mounts pid owner cmd dependent clones daemon
  local own_ns ns seen_ns=":" shown=0 mountpoint users

  [ -n "$dataset" ] || return 0
  if [ "$(id -u)" != "0" ] && command -v sudo >/dev/null 2>&1 && sudo -n true 2>/dev/null; then
    sudo_prefix=(sudo -n)
  fi

  echo "  who holds $dataset:" >&2

  mountpoint="$(zfs get -H -o value mountpoint "$dataset" 2>/dev/null)"
  own_ns="$(readlink /proc/self/ns/mnt 2>/dev/null)"

  if grep -qsE "(^|[[:space:]])$dataset[[:space:]]" /proc/self/mounts; then
    # Mounted in our own namespace. Do NOT scan namespaces here: every
    # namespace cloned from this one carries the same mount, so the scan
    # would name every container and runner on the host and discriminate
    # nothing. What helps is who holds files under it.
    echo "    it is mounted here, at ${mountpoint:-an unknown mountpoint}; the" >&2
    echo "    cleanup unmounts before destroying, so a holder blocks that." >&2
    found=1
    if [ -n "$mountpoint" ] && [ -d "$mountpoint" ] && command -v fuser >/dev/null 2>&1; then
      users="$("${sudo_prefix[@]}" fuser -vm "$mountpoint" 2>&1 |
        grep -avE 'kernel mount|^[[:space:]]*USER' | grep -avFx "$mountpoint:" | head -8)"
      [ -n "$users" ] && printf '    %s\n' "$users" >&2
    fi
  else
    # Not mounted here, so anything that still has it mounted is in a mount
    # namespace of its own and is invisible to `mount` -- the leaked-sandbox
    # case above. One line per namespace, named by a representative process,
    # because one sandbox can hold dozens.
    for mounts in /proc/[0-9]*/mounts; do
      pid="${mounts#/proc/}"
      pid="${pid%/mounts}"
      ns="$("${sudo_prefix[@]}" readlink "/proc/$pid/ns/mnt" 2>/dev/null)"
      [ -n "$ns" ] || continue
      [ "$ns" != "$own_ns" ] || continue
      case "$seen_ns" in *":$ns:"*) continue ;; esac
      "${sudo_prefix[@]}" grep -qsE "(^|[[:space:]])$dataset[[:space:]]" "$mounts" 2>/dev/null || continue
      seen_ns="$seen_ns$ns:"
      owner="$(ps -o user= -p "$pid" 2>/dev/null | tr -d ' ')"
      cmd="$("${sudo_prefix[@]}" tr '\0' ' ' <"/proc/$pid/cmdline" 2>/dev/null | cut -c1-80)"
      echo "    $ns: pid $pid (${owner:-unknown}) ${cmd:-<no cmdline>}" >&2
      echo "      it is mounted there but not here, so SIGTERM may be ignored:" >&2
      echo "      a namespace's init ignores signals it has no handler for." >&2
      found=1
      shown=$((shown + 1))
      if [ "$shown" -ge 10 ]; then
        echo "    (further namespaces not listed)" >&2
        break
      fi
    done
  fi

  # ZFS's own dependents, which EBUSY can mean just as well.
  while read -r dependent; do
    [ -n "$dependent" ] || continue
    echo "    dependent dataset or snapshot: $dependent" >&2
    found=1
  done < <(zfs list -H -o name -r -t snapshot,filesystem "$dataset" 2>/dev/null | grep -vFx "$dataset")
  clones="$(zfs get -H -o value clones "$dataset" 2>/dev/null)"
  if [ -n "$clones" ] && [ "$clones" != "-" ]; then
    echo "    clones: $clones" >&2
    found=1
  fi

  # The sibling-daemon case, named by socket so the reader can tell which
  # worktree it belongs to. This is context, not proof: it deliberately does
  # NOT count as a holder, because a daemon runs on this host whenever any
  # worktree is up, and letting it satisfy the search would suppress the
  # "nothing found" note below in exactly the case that note is for.
  while read -r daemon; do
    [ -n "$daemon" ] || continue
    echo "    context: a daemon is serving a test tree: $daemon" >&2
  done < <(pgrep -a -f 'ah-fs-snapshots-daemon --socket-path' 2>/dev/null |
    sed -E 's/.*--socket-path[[:space:]]+([^[:space:]]+).*/\1/' | sort -u)

  if [ "$found" -eq 0 ]; then
    echo "    no holder found: no process has it mounted, here or in a" >&2
    echo "    namespace of its own, and it has no snapshot, clone or" >&2
    echo "    dependent dataset. Any daemon listed above serves a test tree," >&2
    echo "    which is normal and is not by itself a hold on this one." >&2
    if [ "${#sudo_prefix[@]}" -eq 0 ] && [ "$(id -u)" != "0" ]; then
      echo "    NOTE: this scan ran unprivileged, so a holder owned by another" >&2
      echo "    user or living in a user namespace would not be visible here." >&2
    else
      echo "    This state has been observed to persist and to clear only on" >&2
      echo "    reboot, and is unexplained. Add what you find to" >&2
      echo "    issues/2026-10-23-a-clean-restart-in-one-worktree-destroys-" >&2
      echo "    the-zfs-test-tree-every-other-worktree-is-using.org" >&2
    fi
  fi
  return 0
}

zfs_test_dataset_is_confirmed_absent() {
  local dataset="$1"
  local inventory

  if ! inventory="$(zfs list -H -p -t filesystem -o name 2>/dev/null)"; then
    return 1
  fi
  ! printf '%s\n' "$inventory" | grep -Fqx -- "$dataset"
}

destroy_zfs_test_tree_exact() {
  local root="$1"
  local inventory_scope="${2:-$root}"
  local inventory_output
  local resource
  local progress
  local -a resources=()
  local -a remaining=()

  case "$root" in
  "" | *@*)
    echo "WARNING: refusing invalid ZFS test cleanup root: $root" >&2
    return 1
    ;;
  esac

  if ! inventory_output="$(
    zfs list -H -p -r -t filesystem,snapshot -o name "$inventory_scope" 2>/dev/null
  )"; then
    if zfs_test_dataset_is_confirmed_absent "$root"; then
      return 0
    fi
    echo "WARNING: failed to inventory ZFS test cleanup scope $inventory_scope" >&2
    return 1
  fi

  while IFS= read -r resource; do
    [ -n "$resource" ] && resources+=("$resource")
  done < <(
    printf '%s\n' "$inventory_output" |
      awk -v root="$root" '
        {
          dataset = $1
          sub(/@.*/, "", dataset)
          if (dataset == root || index(dataset, root "/") == 1) rows[++count] = $1
        }
        END { for (i = count; i >= 1; i--) print rows[i] }
      '
  )
  [ "${#resources[@]}" -gt 0 ] || return 0

  # Exact destroy can fail temporarily when a dependency appears later in the
  # inventory (for example an origin snapshot before its clone). Retry only the
  # exact failed targets; never widen the command with -r/-R.
  while [ "${#resources[@]}" -gt 0 ]; do
    progress=0
    remaining=()
    for resource in "${resources[@]}"; do
      if [[ "$resource" != *@* ]]; then
        run_test_zfs_privileged unmount "$resource" >/dev/null 2>&1 || true
      fi
      if run_test_zfs_privileged destroy "$resource"; then
        progress=1
      else
        remaining+=("$resource")
      fi
    done
    if [ "$progress" -eq 0 ]; then
      printf 'WARNING: exact ZFS test cleanup could not remove:' >&2
      printf ' %s' "${remaining[@]}" >&2
      printf '\n' >&2
      # Say what is holding them. The causes look identical in the line
      # above, and guessing between them has cost real time; see
      # report_zfs_test_dataset_holders.
      for resource in "${remaining[@]}"; do
        [[ "$resource" == *@* ]] || report_zfs_test_dataset_holders "$resource"
      done
      return 1
    fi
    resources=("${remaining[@]}")
  done
}

cleanup_legacy_zfs_workspace_pairs_exact() {
  local dataset="$1"
  local clone snapshot suffix expected_snapshot actual_origin
  local snapshots=""
  local filesystems=""
  local failed=0
  local -a paired_clones=()
  local -a paired_snapshots=()

  if ! zfs list -H -o name "$dataset" >/dev/null 2>&1; then
    if zfs_test_dataset_is_confirmed_absent "$dataset"; then
      return 0
    fi
    echo "WARNING: failed to inspect configured shared ZFS test dataset $dataset" >&2
    return 1
  fi
  if ! snapshots="$(zfs list -H -t snapshot -o name 2>/dev/null)"; then
    echo "WARNING: failed to inventory ZFS snapshots for legacy test cleanup" >&2
    return 1
  fi
  if ! filesystems="$(zfs list -H -t filesystem -o name 2>/dev/null)"; then
    echo "WARNING: failed to inventory ZFS filesystems for legacy test cleanup" >&2
    return 1
  fi

  while IFS= read -r clone; do
    case "$clone" in
    "$dataset"-ah_clone_ah_*)
      suffix="${clone#"$dataset-ah_clone_"}"
      expected_snapshot="$dataset@ah_snapshot_$suffix"
      if ! actual_origin="$(zfs get -H -p -o value origin "$clone" 2>/dev/null)"; then
        echo "WARNING: failed to inspect origin for legacy-looking ZFS test clone $clone" >&2
        failed=1
        continue
      fi
      if [[ "$actual_origin" == *$'\n'* ]]; then
        echo "WARNING: ambiguous origin query for legacy-looking ZFS test clone $clone" >&2
        failed=1
        continue
      fi
      if [ "$actual_origin" = "$expected_snapshot" ] &&
        printf '%s\n' "$snapshots" | grep -Fqx -- "$expected_snapshot"; then
        paired_clones+=("$clone")
        paired_snapshots+=("$expected_snapshot")
      elif [ -n "$actual_origin" ] && [ "$actual_origin" != "-" ]; then
        echo "Preserving legacy-looking ZFS test clone $clone with unrelated origin $actual_origin" >&2
      fi
      ;;
    esac
  done <<<"$filesystems"

  [ "${#paired_clones[@]}" -gt 0 ] || return "$failed"
  echo "Removing ${#paired_clones[@]} interrupted legacy AH test ZFS workspace pair(s) for $dataset..."

  for clone in "${paired_clones[@]}"; do
    run_test_zfs_privileged unmount "$clone" >/dev/null 2>&1 || true
    if ! run_test_zfs_privileged destroy "$clone"; then
      echo "WARNING: failed to destroy exact interrupted ZFS test clone $clone; preserving its origin" >&2
      failed=1
      continue
    fi
    for snapshot in "${paired_snapshots[@]}"; do
      suffix="${snapshot#"$dataset@ah_snapshot_"}"
      if [ "$clone" = "$dataset-ah_clone_$suffix" ]; then
        if ! run_test_zfs_privileged destroy "$snapshot"; then
          echo "WARNING: failed to destroy exact interrupted ZFS test snapshot $snapshot" >&2
          failed=1
        fi
        break
      fi
    done
  done
  return "$failed"
}

cleanup_scoped_zfs_test_residue_exact() {
  local dataset="$1"
  local candidate relative root clone origin origin_dataset
  local failed=0
  local clone_failed
  local inventory_output
  local -a inventory=()
  local -a roots=()
  local -a clones=()

  if ! zfs list -H -o name "$dataset" >/dev/null 2>&1; then
    if zfs_test_dataset_is_confirmed_absent "$dataset"; then
      return 0
    fi
    echo "WARNING: failed to inspect configured shared ZFS test dataset $dataset" >&2
    return 1
  fi
  if ! inventory_output="$(
    zfs list -H -p -r -t filesystem -o name "$dataset" 2>/dev/null
  )"; then
    echo "WARNING: failed to inventory scoped ZFS test residue under $dataset" >&2
    return 1
  fi
  while IFS= read -r candidate; do
    [ -n "$candidate" ] && inventory+=("$candidate")
  done <<<"$inventory_output"

  # Root names remain recognizable after a killed test process. Accept only
  # known harness prefixes directly beneath the configured shared test dataset.
  for candidate in "${inventory[@]}"; do
    case "$candidate" in
    "$dataset"/*)
      relative="${candidate#"$dataset/"}"
      [[ "$relative" == */* ]] && continue
      case "$relative" in
      sp_zfs_*)
        [[ "$relative" == *-ah_clone_* || "$relative" == *-ah_branch_* ]] ||
          roots+=("$candidate")
        ;;
      ah_sandbox_test_*)
        [[ "$relative" == *_clone ]] || roots+=("$candidate")
        ;;
      esac
      ;;
    esac
  done

  for root in "${roots[@]}"; do
    clones=()
    clone_failed=0
    for candidate in "${inventory[@]}"; do
      case "$candidate" in
      "$root"-ah_clone_* | "$root"-ah_branch_* | "$root"_clone)
        if ! origin="$(zfs get -H -p -o value origin "$candidate" 2>/dev/null)"; then
          echo "WARNING: failed to inspect origin for test-looking ZFS clone $candidate" >&2
          failed=1
          clone_failed=1
          continue
        fi
        if [[ "$origin" == *$'\n'* ]]; then
          echo "WARNING: ambiguous origin query for test-looking ZFS clone $candidate" >&2
          failed=1
          clone_failed=1
          continue
        fi
        origin_dataset="${origin%%@*}"
        if [ "$origin" != "$origin_dataset" ] &&
          { [ "$origin_dataset" = "$root" ] || [[ "$origin_dataset" == "$root"/* ]]; }; then
          clones+=("$candidate")
        elif [ -n "$origin" ] && [ "$origin" != "-" ]; then
          echo "Preserving test-looking ZFS clone $candidate with unrelated origin $origin" >&2
        fi
        ;;
      esac
    done
    for clone in "${clones[@]}"; do
      if ! destroy_zfs_test_tree_exact "$clone" "$dataset"; then
        echo "WARNING: preserving ZFS test scope $root because clone cleanup failed" >&2
        failed=1
        clone_failed=1
      fi
    done
    if [ "$clone_failed" -eq 0 ] && ! destroy_zfs_test_tree_exact "$root" "$dataset"; then
      failed=1
    fi
  done
  return "$failed"
}
