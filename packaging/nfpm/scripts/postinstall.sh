#!/bin/sh
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Post-installation script for agent-harbor packages.
# Adds the agent-harbor library path to the dynamic linker configuration.

# Add agent-harbor lib path to ld.so.conf if not already present
if [ -d /etc/ld.so.conf.d ]; then
  echo '/usr/lib/agent-harbor' >/etc/ld.so.conf.d/agent-harbor.conf
  ldconfig 2>/dev/null || true
fi
