#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Permissions required by the ZFS test lifecycle. In particular, userprop is
# required for lifecycle tags supplied with `zfs snapshot -o` and
# `zfs clone -o`, while clone is a distinct delegated operation from create.
readonly -a AH_ZFS_TEST_REQUIRED_DELEGATIONS=(
  snapshot
  clone
  create
  destroy
  mount
  mountpoint
  userprop
)

# Populated by ah_zfs_test_delegation_is_complete after a conclusive
# inspection. Callers can report the exact incomplete state without parsing
# `zfs allow` independently.
AH_ZFS_TEST_MISSING_DELEGATIONS=""

ah_zfs_test_required_delegations_csv() {
  local IFS=,
  printf '%s\n' "${AH_ZFS_TEST_REQUIRED_DELEGATIONS[*]}"
}

ah_zfs_test_delegation_is_complete() {
  local user="$1"
  local dataset="$2"
  local allow_output
  local command_status
  local missing_delegations
  local required_delegations

  AH_ZFS_TEST_MISSING_DELEGATIONS=""

  required_delegations="$(ah_zfs_test_required_delegations_csv)"
  if allow_output="$(LC_ALL=C zfs allow "$dataset" 2>&1)"; then
    :
  else
    command_status=$?
    printf 'Failed to inspect ZFS permissions for %s (status %s).\n' \
      "$dataset" "$command_status" >&2
    if [ -n "$allow_output" ]; then
      printf 'zfs allow diagnostic: %s\n' "$allow_output" >&2
    fi
    # Status 1 is reserved below for a successfully parsed but incomplete
    # delegation. Keep command failures distinct so callers never repair after
    # an inconclusive inspection.
    return 2
  fi

  # `zfs allow` has no machine-readable output mode. Parse its documented
  # dataset blocks and scoped user rows without interpolating the dataset,
  # user, or permission names into a regular expression. Descendent grants on
  # ancestors apply to the target; local grants on ancestors and descendent
  # grants on the target do not.
  # https://openzfs.github.io/openzfs-docs/man/master/8/zfs-allow.8.html
  if missing_delegations="$({
    AH_ZFS_EXPECTED_USER="$user" \
      AH_ZFS_EXPECTED_DATASET="$dataset" \
      AH_ZFS_REQUIRED_DELEGATIONS="$required_delegations" \
      awk '
      BEGIN {
        required_count = split(ENVIRON["AH_ZFS_REQUIRED_DELEGATIONS"], required, ",")
        target = ENVIRON["AH_ZFS_EXPECTED_DATASET"]
        saw_dataset_block = 0
        saw_nonempty_record = 0
        malformed = 0
      }

      function is_descendent(dataset, ancestor) {
        return length(ancestor) > 0 &&
          substr(dataset, 1, length(ancestor) + 1) == ancestor "/"
      }

      NF > 0 {
        saw_nonempty_record = 1
      }

      $1 == "----" && $2 == "Permissions" && $3 == "on" && NF >= 4 {
        current_dataset = $4
        applicable_scope = 0
        saw_dataset_block = 1
        next
      }

      $0 == "Local permissions:" {
        applicable_scope = current_dataset == target
        next
      }

      $0 == "Descendent permissions:" {
        applicable_scope = is_descendent(target, current_dataset)
        next
      }

      $0 == "Local+Descendent permissions:" {
        applicable_scope = current_dataset == target ||
          is_descendent(target, current_dataset)
        next
      }

      $0 == "Permission sets:" || $0 == "Create time permissions:" {
        applicable_scope = 0
        next
      }

      /^[^[:space:]]/ {
        applicable_scope = 0
        malformed = 1
        next
      }

      applicable_scope &&
        $1 == "user" &&
        $2 == ENVIRON["AH_ZFS_EXPECTED_USER"] {
        for (field = 3; field <= NF; field++) {
          permission_count = split($field, permissions, ",")
          for (permission = 1; permission <= permission_count; permission++) {
            granted[permissions[permission]] = 1
          }
        }
      }

      END {
        # OpenZFS emits no text when a dataset has no delegation at all.
        # Non-empty output without a dataset block is malformed.
        if ((!saw_dataset_block && saw_nonempty_record) || malformed) {
          exit 2
        }
        for (permission = 1; permission <= required_count; permission++) {
          if (!(required[permission] in granted)) {
            printf "%s%s", separator, required[permission]
            separator = ","
          }
        }
        if (length(separator) > 0) {
          printf "\n"
        }
      }
    ' <<<"$allow_output"
  })"; then
    :
  else
    command_status=$?
    return "$command_status"
  fi

  AH_ZFS_TEST_MISSING_DELEGATIONS="$missing_delegations"
  [ -z "$AH_ZFS_TEST_MISSING_DELEGATIONS" ]
}

# Strict readiness check shared by shell diagnostics and Rust integration
# tests. A missing grant is a hard failure, while an inconclusive `zfs allow`
# inspection retains the helper's distinct status 2.
ah_require_zfs_test_delegation() {
  local user="$1"
  local dataset="$2"
  local command_status
  local required_delegations

  if ah_zfs_test_delegation_is_complete "$user" "$dataset"; then
    printf "ZFS delegation for '%s' is complete for user '%s'.\n" \
      "$dataset" "$user"
    return 0
  else
    command_status=$?
  fi

  required_delegations="$(ah_zfs_test_required_delegations_csv)"
  if [ "$command_status" -eq 1 ]; then
    printf "ZFS delegation for '%s' is incomplete for user '%s'.\n" \
      "$dataset" "$user" >&2
    printf 'Missing delegated permissions: %s\n' \
      "$AH_ZFS_TEST_MISSING_DELEGATIONS" >&2
    printf 'Required delegated permissions: %s\n' \
      "$required_delegations" >&2
  else
    printf "ZFS delegation readiness for '%s' could not be verified for user '%s'.\n" \
      "$dataset" "$user" >&2
  fi
  printf "Run 'just create-test-filesystems' to repair the ZFS test environment.\n" >&2
  return "$command_status"
}

ah_ensure_zfs_test_dataset_access() {
  local user="$1"
  local gid="$2"
  local dataset="$3"
  local mountpoint="$4"
  local dataset_was_created="${5:-0}"
  local required_delegations
  local delegation_was_repaired=0
  local command_status

  case "$dataset_was_created" in
  0 | 1) ;;
  *)
    echo "Invalid ZFS dataset creation state: $dataset_was_created" >&2
    return 2
    ;;
  esac

  if ah_zfs_test_delegation_is_complete "$user" "$dataset"; then
    :
  else
    command_status=$?
    if [ "$command_status" -ne 1 ]; then
      return "$command_status"
    fi
    required_delegations="$(ah_zfs_test_required_delegations_csv)"
    echo "Updating ZFS permissions for $dataset..."
    if sudo zfs allow -u "$user" "$required_delegations" "$dataset"; then
      :
    else
      command_status=$?
      echo "Failed to update ZFS permissions for $dataset." >&2
      return "$command_status"
    fi
    delegation_was_repaired=1
  fi

  # New datasets must be writable even when a complete grant is inherited from
  # an ancestor. Existing datasets retain the prior ownership-repair behavior
  # when stale delegation is repaired.
  if [ "$dataset_was_created" -eq 1 ] ||
    [ "$delegation_was_repaired" -eq 1 ]; then
    if sudo chown -R "$user:$gid" "$mountpoint"; then
      :
    else
      command_status=$?
      echo "Failed to update ownership for ZFS mountpoint $mountpoint." >&2
      return "$command_status"
    fi
  fi
}
