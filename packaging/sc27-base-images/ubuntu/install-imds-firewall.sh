#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# install-imds-firewall.sh — the IMDS leak guard of Agent Harbor's Linux
# session images: specs/Cloud-VM-Bootstrap-Wire.md §6 and the BI3 milestone of
# milestones/Cloud-VM-Bootstrap-Wire.plan.org.
#
# WHAT IT DOES
#   Rejects every outbound packet to the cloud Instance Metadata Service
#   (IMDS) except those of root and of the `ah-enroll` and `spire-agent`
#   service accounts:
#     - IPv4: 169.254.169.254   (AWS, Azure, GCP, OCI, Hetzner, DO, ...)
#     - IPv6: fd00:ec2::254     (AWS IPv6 IMDS endpoint)
#   Root is exempt: cloud-init reads the instance's metadata and user data as
#   root, and so does the bootstrap's Azure userData scrub. Root could remove
#   the rules anyway, so rejecting it would protect nothing and break the boot.
#   Everyone else, the session's `agent` account included, gets an ICMP
#   "administratively prohibited": a fast failure rather than a timeout.
#
# THE FIREWALL TOOL
#   Found by command lookup, never at a fixed path: iptables and ip6tables when
#   both are installed (iptables-nft or iptables-legacy; /usr/sbin on Debian
#   and Ubuntu, the system profile on NixOS), else nft. The lookup searches
#   only the system directories PATH is set to below, never the caller's PATH:
#   the session's readiness check runs this script as root inside the
#   enrollment agent's unit, whose PATH has a directory the agent can write.
#
#   iptables: an AH_IMDS_GUARD chain per family, which OUTPUT jumps to for the
#   metadata address. The jump is inserted as OUTPUT's first rule, so a rule a
#   firewall loaded earlier (ufw's, say) cannot accept the traffic before the
#   guard sees it. nft: an `inet ah_imds_guard` table with its own output hook,
#   replaced atomically (an accept in another table's chain does not end the
#   evaluation of this one). Re-running replaces the rules; it never adds a
#   second copy. Without an IPv6 stack (no /proc/net/if_inet6) there is no
#   IPv6 path to the metadata service and the IPv6 rules are left out.
#
# WHEN IT RUNS
#   - At boot, as root, from ah-imds-firewall.service (before
#     network-pre.target).
#   - With --verify, as root, before the enrollment agent starts (its unit's
#     ExecStartPre=+): the agent starts every session, so no session starts
#     while the guard is not active.
#
# EXIT CODES
#   0   installed, verified active, or uninstalled
#   1   fatal error, or (--verify) the guard is not active
#   2   --check-syntax: the plan was printed and nothing was applied
#
# FLAGS
#   --check-syntax     print the rules the install would apply, with the
#                      placeholder UIDs 1001 and 1002 for the service accounts,
#                      and exit 2. Needs no root and touches nothing; read by
#                      crates/ah-cli/tests/bootstrap_leak_smoke.rs and
#                      scripts/check_session_image_imds_firewall.py.
#   --verify           exit 0 only when the kernel holds exactly the rules the
#                      install applies and, for iptables, the jump to them is
#                      the first rule of OUTPUT (a rule before it could accept
#                      the traffic first). Root only.
#   --uninstall        remove the rules. Root only.
#   --backend NAME     use iptables or nft instead of the lookup's choice.
#   -h, --help         show this message.

set -euo pipefail

# The only directories the firewall tool, and every other command, are looked
# up in (see THE FIREWALL TOOL). All are root-owned on the session images.
PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin:/run/current-system/sw/bin
export PATH
# These would make iptables load its extensions from another directory.
unset XTABLES_LIBDIR IPTABLES_LIB_DIR IP6TABLES_LIB_DIR

PROG="${0##*/}"
AH_CHAIN="AH_IMDS_GUARD"
NFT_TABLE="ah_imds_guard"
IPV4_IMDS="169.254.169.254"
IPV6_IMDS="fd00:ec2::254"
# The service accounts allowed through besides root. The session's account is
# never one of them, and the script refuses to run if one of them is it.
EXEMPT_USERS=("ah-enroll" "spire-agent")
SESSION_USER="agent"
# The service accounts' stand-in UIDs in a --check-syntax plan, in
# EXEMPT_USERS order.
PLACEHOLDER_UIDS=(1001 1002)

usage() {
  cat <<EOF
$PROG — install host-firewall rules that reject IMDS access by every account
        except root and the ah-enroll and spire-agent service accounts.

Usage: $PROG [--check-syntax | --verify | --uninstall] [--backend iptables|nft]

Options:
  --check-syntax    Print the rules the install would apply and exit 2.
  --verify          Exit 0 only when the guard is installed and active.
  --uninstall       Remove the rules.
  --backend NAME    iptables or nft (default: iptables and ip6tables when
                    both are installed, else nft).
  -h, --help        Show this message and exit.
EOF
}

log() { printf '[%s] %s\n' "$PROG" "$*" >&2; }
die() {
  log "ERROR: $*"
  exit 1
}

MODE="install"
BACKEND=""
while [[ $# -gt 0 ]]; do
  case "$1" in
  --check-syntax)
    MODE="check"
    shift
    ;;
  --verify)
    MODE="verify"
    shift
    ;;
  --uninstall)
    MODE="uninstall"
    shift
    ;;
  --backend)
    [[ $# -ge 2 ]] || die "--backend needs a value: iptables or nft"
    BACKEND="$2"
    shift 2
    ;;
  -h | --help)
    usage
    exit 0
    ;;
  *) die "unknown argument: $1 (try --help)" ;;
  esac
done
case "$BACKEND" in
"" | iptables | nft) ;;
*) die "unknown backend: $BACKEND (iptables or nft)" ;;
esac

# ---------------------------------------------------------------------------
# The firewall tool, by command lookup.
# ---------------------------------------------------------------------------
IPTABLES=""
IP6TABLES=""
NFT=""
resolve_backend() {
  if [[ -z "$BACKEND" || "$BACKEND" == "iptables" ]]; then
    IPTABLES="$(command -v iptables || true)"
    IP6TABLES="$(command -v ip6tables || true)"
    if [[ -n "$IPTABLES" && -n "$IP6TABLES" ]]; then
      BACKEND="iptables"
      return 0
    fi
    [[ -z "$BACKEND" ]] || die "iptables and ip6tables are not both installed (searched $PATH)"
  fi
  NFT="$(command -v nft || true)"
  [[ -n "$NFT" ]] || die "neither iptables and ip6tables nor nft is installed (searched $PATH)"
  BACKEND="nft"
}

# ---------------------------------------------------------------------------
# Who is exempt: root, then each exempt service account that exists here. A
# missing account is skipped (it has no processes to exempt), which only ever
# makes the guard stricter.
# ---------------------------------------------------------------------------

# uid_of USER: the account's UID; fails when there is no such account. A
# --check-syntax plan gets the placeholders instead, so it is built by the
# same code as an install without reading this machine's accounts.
uid_of() {
  local i
  if [[ "$MODE" == "check" ]]; then
    for i in "${!EXEMPT_USERS[@]}"; do
      if [[ "${EXEMPT_USERS[$i]}" == "$1" ]]; then
        printf '%s\n' "${PLACEHOLDER_UIDS[$i]-}"
        return 0
      fi
    done
    return 1
  fi
  id -u "$1" 2>/dev/null
}

EXEMPT_UIDS=()
resolve_exempt_uids() {
  local user uid session_uid=""
  EXEMPT_UIDS=(0)
  for user in "${EXEMPT_USERS[@]}"; do
    if ! uid="$(uid_of "$user")"; then
      log "service account '$user' does not exist here; it gets no exemption"
      continue
    fi
    [[ "$uid" =~ ^[0-9]+$ ]] || die "the UID of $user is '$uid', not a number"
    [[ "$uid" == "0" ]] || EXEMPT_UIDS+=("$uid")
  done
  if session_uid="$(uid_of "$SESSION_USER")"; then
    for uid in "${EXEMPT_UIDS[@]}"; do
      [[ "$uid" != "$session_uid" ]] ||
        die "the session account '$SESSION_USER' has UID $session_uid, which would be exempt"
    done
  fi
}

ipv6_stack() { [[ -e /proc/net/if_inet6 ]]; }

# ---------------------------------------------------------------------------
# iptables
# ---------------------------------------------------------------------------

# iptables_chain_rules REJECT UID...: the guard chain as `iptables -S` prints
# it. The install applies these lines and --verify compares against them.
iptables_chain_rules() {
  local reject="$1" uid
  shift
  printf -- '-N %s\n' "$AH_CHAIN"
  for uid in "$@"; do
    printf -- '-A %s -m owner --uid-owner %s -j RETURN\n' "$AH_CHAIN" "$uid"
  done
  printf -- '-A %s -j REJECT --reject-with %s\n' "$AH_CHAIN" "$reject"
}

# iptables_family NAME: the tool, metadata address, prefix length and reject
# type of one address family, as "tool address prefix reject".
iptables_family() {
  case "$1" in
  ipv4) printf '%s %s 32 icmp-admin-prohibited\n' "${IPTABLES:-iptables}" "$IPV4_IMDS" ;;
  ipv6) printf '%s %s 128 icmp6-adm-prohibited\n' "${IP6TABLES:-ip6tables}" "$IPV6_IMDS" ;;
  esac
}

# The families the guard covers on this machine.
families() {
  printf 'ipv4\n'
  if ipv6_stack; then
    printf 'ipv6\n'
  else
    log "no IPv6 stack here (no /proc/net/if_inet6): no IPv6 path to IMDS, IPv6 rules left out"
  fi
}

iptables_plan() {
  local family tool address prefix reject line
  for family in ipv4 ipv6; do
    read -r tool address prefix reject < <(iptables_family "$family")
    printf '# %s: remove any earlier %s and the OUTPUT jumps to it, then:\n' "$tool" "$AH_CHAIN"
    while IFS= read -r line; do
      printf '%s -w %s\n' "$tool" "$line"
    done < <(iptables_chain_rules "$reject" "${EXEMPT_UIDS[@]}")
    printf '%s -w -I OUTPUT 1 -d %s -j %s\n' "$tool" "$address" "$AH_CHAIN"
  done
}

iptables_remove() {
  local tool="$1" address="$2"
  while "$tool" -w -D OUTPUT -d "$address" -j "$AH_CHAIN" 2>/dev/null; do :; done
  "$tool" -w -F "$AH_CHAIN" 2>/dev/null || true
  "$tool" -w -X "$AH_CHAIN" 2>/dev/null || true
}

iptables_install() {
  local family tool address prefix reject line
  local -a args
  while IFS= read -r family; do
    read -r tool address prefix reject < <(iptables_family "$family")
    log "installing $family rules for $address with $tool (exempt UIDs: ${EXEMPT_UIDS[*]})"
    iptables_remove "$tool" "$address"
    while IFS= read -r line; do
      read -r -a args <<<"$line"
      "$tool" -w "${args[@]}"
    done < <(iptables_chain_rules "$reject" "${EXEMPT_UIDS[@]}")
    "$tool" -w -I OUTPUT 1 -d "$address" -j "$AH_CHAIN"
  done < <(families)
}

iptables_verify() {
  local family tool address prefix reject expected actual first status=0
  while IFS= read -r family; do
    read -r tool address prefix reject < <(iptables_family "$family")
    expected="$(iptables_chain_rules "$reject" "${EXEMPT_UIDS[@]}")"
    if ! actual="$("$tool" -w -S "$AH_CHAIN" 2>&1)"; then
      log "$family: $tool has no $AH_CHAIN chain ($actual)"
      status=1
      continue
    fi
    if [[ "$actual" != "$expected" ]]; then
      log "$family: $AH_CHAIN is not the guard this script installs; expected:"$'\n'"$expected"$'\n'"found:"$'\n'"$actual"
      status=1
    fi
    first="$("$tool" -w -S OUTPUT 1 2>/dev/null || true)"
    if [[ "$first" != "-A OUTPUT -d $address/$prefix -j $AH_CHAIN" ]]; then
      log "$family: the first OUTPUT rule is '${first:-none}', not the jump to $AH_CHAIN for $address"
      status=1
    fi
  done < <(families)
  return "$status"
}

iptables_uninstall() {
  local family tool address prefix reject
  for family in ipv4 ipv6; do
    read -r tool address prefix reject < <(iptables_family "$family")
    iptables_remove "$tool" "$address"
  done
}

# ---------------------------------------------------------------------------
# nft
# ---------------------------------------------------------------------------

# nft_rules UID...: the guard chain's hook line and rules, one per line.
nft_rules() {
  local uid
  printf 'type filter hook output priority filter; policy accept;\n'
  for uid in "$@"; do
    printf 'ip daddr %s meta skuid %s return\n' "$IPV4_IMDS" "$uid"
  done
  printf 'ip daddr %s reject with icmp type admin-prohibited\n' "$IPV4_IMDS"
  if [[ "${NFT_IPV6:-1}" == 1 ]]; then
    for uid in "$@"; do
      printf 'ip6 daddr %s meta skuid %s return\n' "$IPV6_IMDS" "$uid"
    done
    printf 'ip6 daddr %s reject with icmpv6 type admin-prohibited\n' "$IPV6_IMDS"
  fi
}

# nft_ruleset UID...: an nft script that replaces the guard table atomically
# (declaring the table first makes the delete succeed when it is absent).
nft_ruleset() {
  local line
  printf 'table inet %s\ndelete table inet %s\n' "$NFT_TABLE" "$NFT_TABLE"
  printf 'table inet %s {\n\tchain output {\n' "$NFT_TABLE"
  while IFS= read -r line; do
    printf '\t\t%s\n' "$line"
  done < <(nft_rules "$@")
  printf '\t}\n}\n'
}

# How nft prints a rule differs between versions (`icmp type admin-prohibited`
# against `icmp admin-prohibited`, `priority 0` against `priority filter`).
nft_normalize() {
  sed -E -e 's/^[[:space:]]+//' -e 's/[[:space:]]+$//' -e 's/ (icmp|icmpv6) type / \1 /' -e 's/ priority 0;/ priority filter;/'
}

nft_install() {
  NFT_IPV6=1
  ipv6_stack || {
    NFT_IPV6=0
    log "no IPv6 stack here (no /proc/net/if_inet6): no IPv6 path to IMDS, IPv6 rules left out"
  }
  log "installing the $NFT_TABLE table with $NFT (exempt UIDs: ${EXEMPT_UIDS[*]})"
  nft_ruleset "${EXEMPT_UIDS[@]}" | "$NFT" -f -
}

nft_verify() {
  local expected actual
  NFT_IPV6=1
  ipv6_stack || NFT_IPV6=0
  if ! actual="$("$NFT" list chain inet "$NFT_TABLE" output 2>&1)"; then
    log "nft has no inet $NFT_TABLE output chain ($actual)"
    return 1
  fi
  actual="$(printf '%s\n' "$actual" | nft_normalize | grep -v -E '^(table |chain |\}$|$)' || true)"
  expected="$(nft_rules "${EXEMPT_UIDS[@]}" | nft_normalize)"
  if [[ "$actual" != "$expected" ]]; then
    log "the $NFT_TABLE table is not the guard this script installs; expected:"$'\n'"$expected"$'\n'"found:"$'\n'"$actual"
    return 1
  fi
}

nft_uninstall() {
  "$NFT" delete table inet "$NFT_TABLE" 2>/dev/null || true
}

# ---------------------------------------------------------------------------
# Main.
# ---------------------------------------------------------------------------
if [[ "$MODE" == "check" ]]; then
  # The plan, with placeholder UIDs, for tests that cannot (and must not)
  # touch the host firewall. The exemptions are resolved as for an install.
  resolve_exempt_uids
  if [[ "$BACKEND" == "nft" ]]; then
    nft_ruleset "${EXEMPT_UIDS[@]}"
  else
    iptables_plan
  fi
  exit 2
fi

# run_backend MODE: the mode's function for the resolved backend.
run_backend() {
  case "$BACKEND:$1" in
  iptables:install) iptables_install ;;
  iptables:verify) iptables_verify ;;
  iptables:uninstall) iptables_uninstall ;;
  nft:install) nft_install ;;
  nft:verify) nft_verify ;;
  nft:uninstall) nft_uninstall ;;
  *) die "no $1 for the backend '$BACKEND'" ;;
  esac
}

[[ "$(id -u)" -eq 0 ]] || die "$MODE requires root"
resolve_backend
resolve_exempt_uids

case "$MODE" in
install)
  run_backend install
  log "IMDS firewall installed ($BACKEND)"
  ;;
verify)
  if ! run_backend verify; then
    die "the IMDS firewall is not active ($BACKEND): refusing to report ready"
  fi
  log "IMDS firewall active ($BACKEND; exempt UIDs: ${EXEMPT_UIDS[*]})"
  ;;
uninstall)
  run_backend uninstall
  log "IMDS firewall uninstalled ($BACKEND)"
  ;;
esac
exit 0
