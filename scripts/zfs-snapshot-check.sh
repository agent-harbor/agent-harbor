#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# ZFS Snapshot Feasibility Checker
# This script analyzes why a ZFS snapshot might fail with "out of space" error

set -euo pipefail

# Colors for output
RED='\033[0;31m'
YELLOW='\033[1;33m'
GREEN='\033[0;32m'
BLUE='\033[0;34m'
NC='\033[0m' # No Color

# Thresholds
POOL_CAPACITY_WARNING=80
POOL_CAPACITY_CRITICAL=93

usage() {
  echo "Usage: $0 <dataset>"
  echo ""
  echo "Analyzes whether a ZFS snapshot can be created on the specified dataset."
  echo ""
  echo "Example:"
  echo "  $0 zfs_root/root/home"
  exit 1
}

print_header() {
  echo -e "\n${BLUE}=== $1 ===${NC}\n"
}

print_ok() {
  echo -e "${GREEN}[OK]${NC} $1"
}

print_warning() {
  echo -e "${YELLOW}[WARNING]${NC} $1"
}

print_error() {
  echo -e "${RED}[ERROR]${NC} $1"
}

print_info() {
  echo -e "${BLUE}[INFO]${NC} $1"
}

# Convert human-readable sizes to bytes for comparison
to_bytes() {
  numfmt --from=iec "$1" 2>/dev/null || echo "0"
}

# Main checks
main() {
  if [[ $# -ne 1 ]]; then
    usage
  fi

  local dataset="$1"
  local issues_found=0

  # Verify dataset exists
  if ! zfs list -H -o name "$dataset" &>/dev/null; then
    print_error "Dataset '$dataset' does not exist."
    exit 1
  fi

  # Extract pool name from dataset
  local pool="${dataset%%/*}"

  echo -e "${BLUE}"
  echo "╔════════════════════════════════════════════════════════════╗"
  echo "║           ZFS Snapshot Feasibility Checker                 ║"
  echo "╚════════════════════════════════════════════════════════════╝"
  echo -e "${NC}"
  echo "Dataset: $dataset"
  echo "Pool:    $pool"

  # =========================================================================
  # CHECK 1: Pool Capacity
  # =========================================================================
  print_header "Pool Capacity Check"

  local pool_info
  pool_info=$(zpool list -H -o name,size,alloc,free,capacity "$pool")
  local pool_size pool_alloc pool_free pool_cap
  pool_size=$(echo "$pool_info" | awk '{print $2}')
  pool_alloc=$(echo "$pool_info" | awk '{print $3}')
  pool_free=$(echo "$pool_info" | awk '{print $4}')
  pool_cap=$(echo "$pool_info" | awk '{print $5}' | tr -d '%')

  echo "Pool Size:      $pool_size"
  echo "Pool Allocated: $pool_alloc"
  echo "Pool Free:      $pool_free"
  echo "Pool Capacity:  ${pool_cap}%"
  echo ""

  if [[ "$pool_cap" -ge "$POOL_CAPACITY_CRITICAL" ]]; then
    print_error "Pool is ${pool_cap}% full (critical threshold: ${POOL_CAPACITY_CRITICAL}%)"
    print_info "ZFS reserves ~1.5-3% of pool space for internal operations (slop space)."
    print_info "When the pool is this full, snapshot creation may fail."
    ((++issues_found))
  elif [[ "$pool_cap" -ge "$POOL_CAPACITY_WARNING" ]]; then
    print_warning "Pool is ${pool_cap}% full (warning threshold: ${POOL_CAPACITY_WARNING}%)"
    print_info "Consider freeing space to maintain good performance."
  else
    print_ok "Pool capacity is healthy at ${pool_cap}%"
  fi

  # =========================================================================
  # CHECK 2: Dataset Quota
  # =========================================================================
  print_header "Dataset Quota Check"

  local quota refquota used avail
  quota=$(zfs get -H -o value quota "$dataset")
  refquota=$(zfs get -H -o value refquota "$dataset")
  used=$(zfs get -H -o value used "$dataset")
  avail=$(zfs get -H -o value available "$dataset")

  echo "Dataset Used:      $used"
  echo "Dataset Available: $avail"
  echo "Quota:             $quota"
  echo "Refquota:          $refquota"
  echo ""

  if [[ "$quota" != "none" ]]; then
    local quota_bytes used_bytes quota_usage_pct
    quota_bytes=$(to_bytes "$quota")
    used_bytes=$(to_bytes "$used")
    quota_usage_pct=$(awk "BEGIN {printf \"%.1f\", $used_bytes * 100 / $quota_bytes}")

    if awk "BEGIN {exit !($quota_usage_pct >= 95)}"; then
      print_error "Dataset is at ${quota_usage_pct}% of its quota ($used / $quota)"
      ((++issues_found))
    elif awk "BEGIN {exit !($quota_usage_pct >= 80)}"; then
      print_warning "Dataset is at ${quota_usage_pct}% of its quota ($used / $quota)"
    else
      print_ok "Dataset quota usage is healthy at ${quota_usage_pct}%"
    fi
  else
    print_ok "No quota set on dataset"
  fi

  if [[ "$refquota" != "none" ]]; then
    local refer refquota_bytes refer_bytes refquota_usage_pct
    refer=$(zfs get -H -o value referenced "$dataset")
    refquota_bytes=$(to_bytes "$refquota")
    refer_bytes=$(to_bytes "$refer")
    refquota_usage_pct=$(awk "BEGIN {printf \"%.1f\", $refer_bytes * 100 / $refquota_bytes}")

    if awk "BEGIN {exit !($refquota_usage_pct >= 95)}"; then
      print_error "Dataset referenced data is at ${refquota_usage_pct}% of refquota ($refer / $refquota)"
      ((++issues_found))
    elif awk "BEGIN {exit !($refquota_usage_pct >= 80)}"; then
      print_warning "Dataset referenced data is at ${refquota_usage_pct}% of refquota"
    else
      print_ok "Dataset refquota usage is healthy"
    fi
  else
    print_ok "No refquota set on dataset"
  fi

  # =========================================================================
  # CHECK 3: Reservations
  # =========================================================================
  print_header "Reservation Check"

  local reservation refreservation
  reservation=$(zfs get -H -o value reservation "$dataset")
  refreservation=$(zfs get -H -o value refreservation "$dataset")

  echo "Reservation:      $reservation"
  echo "Refreservation:   $refreservation"
  echo ""

  if [[ "$refreservation" != "none" ]]; then
    local refreserv_bytes avail_parent parent_dataset
    refreserv_bytes=$(to_bytes "$refreservation")

    # Get parent dataset available space
    parent_dataset="${dataset%/*}"
    if [[ "$parent_dataset" == "$dataset" ]]; then
      parent_dataset="$pool"
    fi
    local parent_avail
    parent_avail=$(zfs get -H -o value available "$parent_dataset")
    local parent_avail_bytes
    parent_avail_bytes=$(to_bytes "$parent_avail")

    echo "Parent dataset:           $parent_dataset"
    echo "Parent available:         $parent_avail"
    echo ""

    # Check if refreservation is consuming significant pool space
    local pool_free_bytes
    pool_free_bytes=$(to_bytes "$pool_free")

    if awk "BEGIN {exit !($refreserv_bytes > $parent_avail_bytes)}"; then
      print_error "Refreservation ($refreservation) exceeds parent available space ($parent_avail)"
      print_info "This refreservation is reserving pool space and may prevent snapshots."
      print_info "Consider: zfs set refreservation=none $dataset"
      ((++issues_found))
    elif awk "BEGIN {exit !($refreserv_bytes > $pool_free_bytes * 0.5)}"; then
      print_warning "Refreservation ($refreservation) is consuming significant pool space"
      print_info "This may limit space available for snapshot metadata."
      print_info "Consider reducing: zfs set refreservation=<smaller_value> $dataset"
      ((++issues_found))
    else
      print_ok "Refreservation is not blocking operations"
    fi
  else
    print_ok "No refreservation set on dataset"
  fi

  if [[ "$reservation" != "none" ]]; then
    print_warning "Dataset has a reservation of $reservation"
    print_info "This guarantees space but doesn't typically block snapshots."
  else
    print_ok "No reservation set on dataset"
  fi

  # Check for reservations on sibling/other datasets
  echo ""
  print_info "Checking reservations across the pool..."
  local reservations
  reservations=$(zfs get -H -o name,value reservation,refreservation -r "$pool" 2>/dev/null |
    grep -v $'\tnone' | grep -v $'\t-' | grep -v "^$" || true)

  if [[ -n "$reservations" ]]; then
    echo ""
    echo "Datasets with reservations:"
    echo "$reservations" | while read -r line; do
      echo "  $line"
    done
  else
    print_ok "No reservations found on any dataset in the pool"
  fi

  # =========================================================================
  # CHECK 4: Snapshot Count
  # =========================================================================
  print_header "Snapshot Analysis"

  local snapshot_count
  snapshot_count=$(zfs list -H -t snapshot -o name -r "$dataset" 2>/dev/null | wc -l)
  echo "Existing snapshots on dataset: $snapshot_count"

  if [[ "$snapshot_count" -gt 100 ]]; then
    print_warning "Large number of snapshots ($snapshot_count) may impact performance"
    print_info "Consider pruning old snapshots."
  else
    print_ok "Snapshot count is reasonable"
  fi

  # Calculate total space used by snapshots
  local snapshot_space
  snapshot_space=$(zfs get -H -o value usedbysnapshots "$dataset")
  echo "Space used by snapshots: $snapshot_space"

  local usedbysnapshots_bytes avail_bytes
  usedbysnapshots_bytes=$(to_bytes "$snapshot_space")
  avail_bytes=$(to_bytes "$avail")

  if awk "BEGIN {exit !($usedbysnapshots_bytes > $avail_bytes)}"; then
    print_warning "Snapshots are using more space ($snapshot_space) than currently available ($avail)"
    print_info "Deleting snapshots would free significant space."
  fi

  # =========================================================================
  # CHECK 5: Pool Health
  # =========================================================================
  print_header "Pool Health Check"

  local pool_health
  pool_health=$(zpool list -H -o health "$pool")
  echo "Pool health: $pool_health"

  if [[ "$pool_health" != "ONLINE" ]]; then
    print_error "Pool is not ONLINE (status: $pool_health)"
    print_info "Pool issues may prevent snapshot creation."
    ((++issues_found))
  else
    print_ok "Pool is healthy"
  fi

  # Check for ongoing scrub/resilver
  local pool_status
  pool_status=$(zpool status "$pool")

  if echo "$pool_status" | grep -q "scrub in progress"; then
    print_info "A scrub is in progress (may slow operations but shouldn't block snapshots)"
  fi

  if echo "$pool_status" | grep -q "resilver in progress"; then
    print_warning "A resilver is in progress (may affect performance)"
  fi

  # =========================================================================
  # Summary
  # =========================================================================
  print_header "Summary"

  if [[ "$issues_found" -eq 0 ]]; then
    print_ok "No issues detected. Snapshot creation should succeed."
    echo ""
    echo "Try creating a snapshot with:"
    echo "  sudo zfs snapshot ${dataset}@test_snapshot"
  else
    print_error "Found $issues_found potential issue(s) that may prevent snapshot creation."
    echo ""
    echo "Recommended actions:"

    # Provide specific recommendations based on what was found
    if [[ "$refreservation" != "none" ]]; then
      echo "  1. Remove or reduce refreservation:"
      echo "     sudo zfs set refreservation=none $dataset"
      echo ""
    fi

    if [[ "$pool_cap" -ge "$POOL_CAPACITY_WARNING" ]]; then
      echo "  2. Free up pool space by removing old snapshots:"
      echo "     zfs list -t snapshot -o name,used -S used -r $dataset | head -20"
      echo "     sudo zfs destroy <snapshot_name>"
      echo ""
    fi
  fi

  return $issues_found
}

main "$@"
