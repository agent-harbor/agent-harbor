#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# install-ah-session-services.sh -- turn an Ubuntu system with `ah` installed
# into an Agent Harbor session guest: the enrollment-daemon accounts, the
# sudoers bridge ExecuteAgent uses, the IMDS leak guard, and the systemd units
# a session needs (specs/Cloud-VM-Base-Images.md §3, "AH systemd units"):
#
#   ah-imds-firewall.service            boot oneshot: rejects the instance
#                                       metadata service for every account
#                                       but root and ah-enroll
#                                       (install-imds-firewall.sh, installed
#                                       as /usr/local/lib/agent-harbor/)
#   ah-bootstrap-from-carrier.service   first-boot oneshot: reads the BI1
#                                       bootstrap carrier (cloud-init user
#                                       data), scrubs it, seeds the enrollment
#   ah-server-enrollment-agent.service  the long-lived enrollment agent that
#                                       redeems the enrollment and runs
#                                       sessions; bound to the guard and
#                                       verifying it before it starts
#
# It is the one provisioning step shared by every Ubuntu-based (Family B)
# session guest, so they cannot drift apart:
#   - packaging/sc27-base-images/ubuntu/Dockerfile (the OCI base image),
#   - infra/packer/aws-session-base.pkr.hcl (the AWS session base AMI),
#   - the NSP10 local-VM test, which runs it on a plain Ubuntu cloud image
#     booted under QEMU/KVM (tests/nsp10-session-guest/run.sh),
#   - the launcher's plain-base guest, which runs it on a plain cloud instance
#     (crates/ah-named-starting-points/src/session_guest.rs).
# scripts/check_session_image_imds_firewall.py checks each of them hands it
# the guard's files.
#
# Usage (as root):
#   install-ah-session-services.sh [UNIT_DIR]
#
# UNIT_DIR holds the unit files and install-imds-firewall.sh (default: this
# script's directory, where they live in the repository). `ah` must already be
# installed as /usr/bin/ah (install-ah.sh does that). A firewall tool (iptables
# and ip6tables, or nft) must be installed, or be installable with apt-get.
#
# Environment:
#   AH_INSTALL_AGENTHARBORFS_UNIT  1: install and enable
#                                  agentharborfs-daemon.service; 0: do not;
#                                  unset: only when /usr/bin/agentharborfs-daemon
#                                  is installed (the unit cannot start without
#                                  it).
#
# The script is idempotent: running it again changes nothing.

set -euo pipefail

# cspell:ignore setpriority PRIO

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
UNIT_DIR="${1:-$SCRIPT_DIR}"

if [ "$(id -u)" -ne 0 ]; then
  echo "install-ah-session-services.sh: must run as root" >&2
  exit 1
fi
if [ ! -x /usr/bin/ah ]; then
  echo "install-ah-session-services.sh: /usr/bin/ah is not installed" >&2
  exit 1
fi
for unit in ah-server-enrollment-agent.service ah-bootstrap-from-carrier.service ah-imds-firewall.service install-imds-firewall.sh; do
  if [ ! -f "$UNIT_DIR/$unit" ]; then
    echo "install-ah-session-services.sh: $UNIT_DIR/$unit is missing" >&2
    exit 1
  fi
done

case "${AH_INSTALL_AGENTHARBORFS_UNIT:-}" in
1) install_agentharborfs=1 ;;
0) install_agentharborfs=0 ;;
"")
  if [ -x /usr/bin/agentharborfs-daemon ]; then
    install_agentharborfs=1
  else
    install_agentharborfs=0
  fi
  ;;
*)
  echo "install-ah-session-services.sh: AH_INSTALL_AGENTHARBORFS_UNIT must be 0 or 1" >&2
  exit 1
  ;;
esac

echo "=== Agent Harbor session services ==="

# The SC27-pinned UIDs/groups: ah-enroll (602) and agent (605). The package
# may have created some of them already (depending on packaging policy), so
# each is created only when missing.
if ! getent group ah-enroll >/dev/null; then groupadd -g 602 ah-enroll; fi
if ! id ah-enroll >/dev/null 2>&1; then
  useradd -u 602 -g 602 -d /var/lib/ah -s /usr/sbin/nologin --no-create-home ah-enroll
fi
if ! getent group ah-enroll-admin >/dev/null; then groupadd ah-enroll-admin; fi
if ! getent group ah-enroll-client >/dev/null; then groupadd ah-enroll-client; fi
usermod -a -G ah-enroll-admin,ah-enroll-client ah-enroll
if ! getent group agent >/dev/null; then groupadd -g 605 agent; fi
if ! id agent >/dev/null 2>&1; then
  useradd -u 605 -g 605 -d /home/agent -m -s /bin/bash agent
fi
# The agent account has no password, but it must not be *locked*: useradd
# leaves the password field `!`, and OpenSSH refuses every login to a locked
# account ("account is locked"), including the break-glass key the bootstrap
# installs for the session's creator and the launcher's own key. `*` matches
# no password without locking the account (shadow(5), sshd(8)).
case "$(getent shadow agent | cut -d: -f2)" in
'!'*) usermod -p '*' agent ;;
esac
install -d -m 0700 -o ah-enroll -g ah-enroll /var/lib/ah
install -d -m 0700 -o ah-enroll -g ah-enroll /var/lib/ah/enrollment-daemon

# Let the enrollment daemon's service account run only the internal
# drop-privs helper as root; that helper immediately switches to the
# unprivileged agent user before executing the agent.
#
# `!pam_session`: sudo opens no PAM session for this bridge. Ubuntu's
# /etc/pam.d/sudo requires pam_limits in its session stack, which calls
# setpriority(2); the enrollment agent's unit forbids that syscall family
# (`SystemCallFilter=~@resources`), so the session failed ("pam_limits: Could
# not set limit for PRIO_PROCESS") and no agent could start. The helper drops
# to the agent account itself, so the session setup is not needed.
sudoers_tmp="$(mktemp)"
{
  echo 'Defaults:ah-enroll !pam_session'
  echo 'Defaults:ah-enroll env_keep += "PATH PWD NIX_CONFIG NIX_SSL_CERT_FILE SSL_CERT_FILE AH_NIX_DEVSHELL AH_AGENT_NIX_DEVSHELL AH_AGENT_NIX_DEVELOP AGENTHARBORFS_INTERPOSE_SOCKET AGENTHARBORFS_INTERPOSE_EXE AGENTHARBORFS_INTERPOSE_RUNTIME_DIR AGENTHARBORFS_BRANCH_ID LD_PRELOAD DYLD_INSERT_LIBRARIES OPENAI_API_BASE OPENAI_BASE_URL HTTP_PROXY HTTPS_PROXY NO_PROXY"'
  echo 'ah-enroll ALL=(root) NOPASSWD: SETENV: /usr/bin/ah --log-file /dev/null server drop-privs-exec *'
  echo 'ah-enroll ALL=(root) NOPASSWD: SETENV: /usr/local/bin/ah --log-file /dev/null server drop-privs-exec *'
} >"$sudoers_tmp"
if command -v visudo >/dev/null 2>&1; then
  visudo -cf "$sudoers_tmp" >/dev/null
fi
install -d -m 0755 /etc/sudoers.d
install -m 0440 "$sudoers_tmp" /etc/sudoers.d/ah-enroll-agent
rm -f "$sudoers_tmp"

# The IMDS leak guard (specs/Cloud-VM-Bootstrap-Wire.md §6). Its script finds
# the firewall tool by command lookup in the system directories, so the tool
# is looked up here the same way: a check for one fixed path is what left the
# guard skipped on Ubuntu, which ships iptables in /usr/sbin, not /usr/bin.
firewall_tool_present() {
  (
    PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin
    { command -v iptables && command -v ip6tables; } >/dev/null 2>&1 ||
      command -v nft >/dev/null 2>&1
  )
}
if ! firewall_tool_present; then
  if command -v apt-get >/dev/null 2>&1; then
    echo "Installing iptables for the IMDS firewall"
    DEBIAN_FRONTEND=noninteractive apt-get update -q
    DEBIAN_FRONTEND=noninteractive apt-get install -y -q --no-install-recommends iptables
  fi
  if ! firewall_tool_present; then
    # Fail the image build rather than ship a guest whose enrollment agent
    # would refuse every session at boot.
    echo "install-ah-session-services.sh: neither iptables and ip6tables nor nft is installed; the IMDS firewall cannot run" >&2
    exit 1
  fi
fi
# Root-owned and read-only to everyone else: the units run it as root.
install -D -m 0755 "$UNIT_DIR/install-imds-firewall.sh" /usr/local/lib/agent-harbor/install-imds-firewall.sh

# The units. They are installed from the repository's copies rather than the
# package's, so the guest works whether or not the package's post-install ran
# `systemctl daemon-reload`. ah-imds-firewall.service is enabled for every
# boot; the enrollment agent is bound to it as well, so it would be pulled in
# even without that.
units=(ah-imds-firewall.service ah-server-enrollment-agent.service ah-bootstrap-from-carrier.service)
if [ "$install_agentharborfs" = 1 ]; then
  units+=(agentharborfs-daemon.service)
fi
for unit in "${units[@]}"; do
  install -m 0644 "$UNIT_DIR/$unit" "/etc/systemd/system/$unit"
done
# `systemctl enable` only creates the [Install] symlinks, so it works both on
# a booted system and inside an image build without a running systemd.
systemctl enable "${units[@]}"

echo "Agent Harbor session services installed: ${units[*]}"
