#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# install-imds-firewall.sh — Linux base-image firewall installer for
# Agent Harbor cloud VMs.  Implements the IPv4 + IPv6 IMDS-leak guard
# specified in `specs/Cloud-VM-Bootstrap-Wire.md §6` and the
# `BI3` milestone of `Cloud-VM-Bootstrap-Wire.plan.org`.
#
# WHAT IT DOES
#   Installs iptables / ip6tables OWNER-match rules that BLOCK every
#   outbound packet to the cloud Instance Metadata Service (IMDS)
#   except those originating from the `ah-enroll` and `spire-agent`
#   service users.
#
#   Targets:
#     - IPv4: 169.254.169.254   (AWS, Azure, GCP, OCI, Hetzner, DO, …)
#     - IPv6: fd00:ec2::254     (AWS IPv6 IMDS endpoint)
#
#   Rules live in their own named chain (AH_IMDS_GUARD) so the script
#   is idempotent: re-running flushes and re-creates the chain rather
#   than appending duplicate rules.
#
# WHEN IT RUNS
#   Invoked at boot by `ah-imds-firewall.service` (a systemd oneshot
#   ordered Before=network-pre.target) so the rules are in place
#   before any user-space service has a chance to query IMDS.
#
# REQUIRES
#   - root (for iptables/ip6tables and useradd lookups)
#   - the `ah-enroll` and `spire-agent` users to already exist
#     (created by the base-image postinstall script). A missing user is
#     not exempted (logged); the guard is installed all the same, because
#     a guard that is not installed exempts everyone.
#
# ENVIRONMENT
#   AH_IMDS_ALLOWED_USERS  whitespace-separated users to exempt instead of
#                          `ah-enroll` and `spire-agent`, for an image whose
#                          service accounts differ (the NixOS session image,
#                          nix/nixos-modules/ah-imds-firewall.nix).
#
# EXIT CODES
#   0   rules installed (or re-installed) successfully
#   1   fatal error (missing tooling, missing user, iptables refused)
#   2   ran in --check-syntax mode only, no rules applied
#
# FLAGS
#   --check-syntax     parse + validate only; do not touch iptables.
#                      Used by the BI3 `bootstrap_leak_smoke` test which
#                      can't (and shouldn't) mutate the host firewall.
#   --uninstall        remove the AH_IMDS_GUARD chain and jumps to it.
#   -h, --help         show this message.

set -euo pipefail

PROG="$(basename "$0")"
AH_CHAIN="AH_IMDS_GUARD"
IPV4_IMDS="169.254.169.254"
IPV6_IMDS="fd00:ec2::254"
ALLOWED_USERS=("ah-enroll" "spire-agent")
if [[ -n "${AH_IMDS_ALLOWED_USERS:-}" ]]; then
  read -r -a ALLOWED_USERS <<<"$AH_IMDS_ALLOWED_USERS"
fi

usage() {
  cat <<EOF
$PROG — install host-firewall rules blocking IMDS access except for the
        ah-enroll and spire-agent service users.

Usage: $PROG [--check-syntax] [--uninstall] [-h|--help]

Options:
  --check-syntax    Validate the script and the would-be iptables
                    commands without applying them. Exits 2 when the
                    syntax is well-formed.
  --uninstall       Remove the $AH_CHAIN chain and the OUTPUT jumps.
  -h, --help        Show this message and exit.
EOF
}

log() { printf '[%s] %s\n' "$PROG" "$*" >&2; }
die() {
  log "ERROR: $*"
  exit 1
}

MODE="install"
while [[ $# -gt 0 ]]; do
  case "$1" in
  --check-syntax)
    MODE="check"
    shift
    ;;
  --uninstall)
    MODE="uninstall"
    shift
    ;;
  -h | --help)
    usage
    exit 0
    ;;
  *) die "unknown argument: $1 (try --help)" ;;
  esac
done

# ---------------------------------------------------------------------------
# Resolve UIDs for the allowed service users.
# ---------------------------------------------------------------------------
# Prints the UID of each allowed user that exists, one per line. A missing
# user is logged and skipped: it is not exempted, every other user still
# is, and the guard rejects everyone else. This function used to return at
# the first missing user, before printing any UID, so the guard then
# exempted no user at all.
resolve_uids() {
  local u uid
  for u in "${ALLOWED_USERS[@]}"; do
    if uid="$(id -u "$u" 2>/dev/null)"; then
      printf '%s\n' "$uid"
    else
      log "user '$u' not found (postinstall script should create it); not exempted"
    fi
  done
}

# ---------------------------------------------------------------------------
# Build the rule list. Emits one shell-quoted iptables/ip6tables
# command per line on stdout. Caller chooses whether to eval them
# (install path) or just print them (check-syntax path).
# ---------------------------------------------------------------------------
emit_rules() {
  local ipt="$1"       # iptables or ip6tables
  local target_ip="$2" # 169.254.169.254 or fd00:ec2::254
  shift 2
  local -a uids=("$@")

  # 1. Detach any prior jump from OUTPUT to the chain. First: a chain
  #    OUTPUT still jumps to cannot be deleted, and a re-run then died at
  #    `-N` below after flushing the chain, leaving it empty (no REJECT).
  printf '%s -D OUTPUT -d %s -j %s 2>/dev/null || true\n' "$ipt" "$target_ip" "$AH_CHAIN"

  # 2. Flush + delete the chain if it already exists (idempotency).
  printf '%s -F %s 2>/dev/null || true\n' "$ipt" "$AH_CHAIN"
  printf '%s -X %s 2>/dev/null || true\n' "$ipt" "$AH_CHAIN"

  # 3. Create a fresh chain.
  printf '%s -N %s\n' "$ipt" "$AH_CHAIN"

  # 4. Allow each allowed UID through.
  local uid
  for uid in "${uids[@]}"; do
    printf '%s -A %s -m owner --uid-owner %s -j RETURN\n' "$ipt" "$AH_CHAIN" "$uid"
  done

  # 5. Reject everything else with an ICMP "administratively prohibited"
  #    so callers see a fast failure rather than a TCP timeout.
  if [[ "$ipt" == "ip6tables" ]]; then
    printf '%s -A %s -j REJECT --reject-with icmp6-adm-prohibited\n' "$ipt" "$AH_CHAIN"
  else
    printf '%s -A %s -j REJECT --reject-with icmp-admin-prohibited\n' "$ipt" "$AH_CHAIN"
  fi

  # 6. Wire OUTPUT → AH_IMDS_GUARD for the target IP.
  printf '%s -A OUTPUT -d %s -j %s\n' "$ipt" "$target_ip" "$AH_CHAIN"
}

# ---------------------------------------------------------------------------
# Uninstall path: flush + delete chain on both IPv4 and IPv6.
# ---------------------------------------------------------------------------
do_uninstall() {
  local ipt target_ip
  for ipt in iptables ip6tables; do
    target_ip="$IPV4_IMDS"
    [[ "$ipt" == "ip6tables" ]] && target_ip="$IPV6_IMDS"
    "$ipt" -D OUTPUT -d "$target_ip" -j "$AH_CHAIN" 2>/dev/null || true
    "$ipt" -F "$AH_CHAIN" 2>/dev/null || true
    "$ipt" -X "$AH_CHAIN" 2>/dev/null || true
  done
  log "uninstalled $AH_CHAIN chain"
}

# ---------------------------------------------------------------------------
# Main.
# ---------------------------------------------------------------------------
if [[ "$MODE" == "check" ]]; then
  # Validate syntax: just emit the rules to stdout with placeholder
  # UIDs so the caller (the bootstrap_leak_smoke test) can assert the
  # expected commands without needing root.
  emit_rules iptables "$IPV4_IMDS" 1001 1002
  emit_rules ip6tables "$IPV6_IMDS" 1001 1002
  exit 2
fi

if [[ "$MODE" == "uninstall" ]]; then
  [[ "$(id -u)" -eq 0 ]] || die "uninstall requires root"
  do_uninstall
  exit 0
fi

# Install path.
[[ "$(id -u)" -eq 0 ]] || die "install requires root"
command -v iptables >/dev/null 2>&1 || die "iptables not on PATH"
command -v ip6tables >/dev/null 2>&1 || die "ip6tables not on PATH"

mapfile -t UIDS < <(resolve_uids)

log "installing IPv4 rules for $IPV4_IMDS (allowed UIDs: ${UIDS[*]})"
while IFS= read -r cmd; do
  eval "$cmd"
done < <(emit_rules iptables "$IPV4_IMDS" "${UIDS[@]}")

log "installing IPv6 rules for $IPV6_IMDS (allowed UIDs: ${UIDS[*]})"
while IFS= read -r cmd; do
  eval "$cmd"
done < <(emit_rules ip6tables "$IPV6_IMDS" "${UIDS[@]}")

log "IMDS firewall installed"
exit 0
