#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# harden-ssh.sh -- Harden SSH configuration for the pre-built VM image.
#
# This script disables password authentication and root login, enforces
# key-only authentication, and applies additional SSH security hardening.
# It is executed as a Packer provisioner inside the VM being built.
#
# The hardening follows the CIS benchmark recommendations for SSH:
#   - Disable password authentication (PasswordAuthentication no)
#   - Disable root login (PermitRootLogin no)
#   - Disable empty passwords (PermitEmptyPasswords no)
#   - Disable X11 forwarding (X11Forwarding no)
#   - Limit maximum authentication attempts (MaxAuthTries 3)
#   - Disable challenge-response authentication
#
# References:
#   - CIS SSH benchmark:  https://www.cisecurity.org/benchmark/distribution_independent_linux
#   - sshd_config(5):     https://man.openbsd.org/sshd_config.5

set -euo pipefail

SSHD_CONFIG="/etc/ssh/sshd_config"

echo "=== SSH Hardening ==="
echo "Configuring: ${SSHD_CONFIG}"

# ---------------------------------------------------------------------------
# Backup original config
# ---------------------------------------------------------------------------

if [ -f "${SSHD_CONFIG}" ]; then
  cp "${SSHD_CONFIG}" "${SSHD_CONFIG}.bak"
  echo "Backed up original config to ${SSHD_CONFIG}.bak"
fi

# ---------------------------------------------------------------------------
# Apply hardening
# ---------------------------------------------------------------------------

# Helper: set or add a directive in sshd_config.
# If the directive exists (even commented out), replace the first occurrence.
# Otherwise, append it.
set_sshd_option() {
  local key="$1"
  local value="$2"

  if grep -qE "^#?\s*${key}\b" "${SSHD_CONFIG}" 2>/dev/null; then
    # Replace the first occurrence (whether commented or not).
    sed -i "0,/^#\?\s*${key}\b/s/.*/${key} ${value}/" "${SSHD_CONFIG}"
  else
    echo "${key} ${value}" >>"${SSHD_CONFIG}"
  fi
  echo "  ${key} ${value}"
}

echo "Applying SSH hardening directives..."

# Disable password-based authentication entirely.
set_sshd_option "PasswordAuthentication" "no"
set_sshd_option "ChallengeResponseAuthentication" "no"
set_sshd_option "KbdInteractiveAuthentication" "no"

# Disable root login.
set_sshd_option "PermitRootLogin" "no"

# Disallow empty passwords.
set_sshd_option "PermitEmptyPasswords" "no"

# Disable X11 forwarding (not needed for headless VM).
set_sshd_option "X11Forwarding" "no"

# Limit authentication attempts to reduce brute-force exposure.
set_sshd_option "MaxAuthTries" "3"

# Enforce public key authentication.
set_sshd_option "PubkeyAuthentication" "yes"

# Use protocol 2 only (the default since OpenSSH 7.6, but be explicit).
set_sshd_option "Protocol" "2"

# Log authentication events for auditing.
set_sshd_option "LogLevel" "VERBOSE"

# ---------------------------------------------------------------------------
# Validate the configuration
# ---------------------------------------------------------------------------

echo ""
echo "Validating sshd configuration..."
if command -v sshd >/dev/null 2>&1; then
  if sshd -t -f "${SSHD_CONFIG}" 2>/dev/null; then
    echo "sshd configuration: VALID"
  else
    echo "WARNING: sshd -t reported errors.  Restoring backup."
    if [ -f "${SSHD_CONFIG}.bak" ]; then
      cp "${SSHD_CONFIG}.bak" "${SSHD_CONFIG}"
    fi
    exit 1
  fi
else
  echo "sshd binary not found; skipping syntax validation."
fi

# ---------------------------------------------------------------------------
# Create the .ssh directory for the default AH user
# ---------------------------------------------------------------------------

AH_USER="ah"
AH_HOME="/home/${AH_USER}"

if id "${AH_USER}" >/dev/null 2>&1; then
  echo "Creating .ssh directory for user '${AH_USER}'..."
  mkdir -p "${AH_HOME}/.ssh"
  chmod 700 "${AH_HOME}/.ssh"
  touch "${AH_HOME}/.ssh/authorized_keys"
  chmod 600 "${AH_HOME}/.ssh/authorized_keys"
  chown -R "${AH_USER}:${AH_USER}" "${AH_HOME}/.ssh" 2>/dev/null ||
    chown -R "${AH_USER}" "${AH_HOME}/.ssh"
  echo "SSH key directory prepared for user '${AH_USER}'."
fi

echo ""
echo "SSH hardening complete."
