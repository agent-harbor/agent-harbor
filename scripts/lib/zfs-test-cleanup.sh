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
