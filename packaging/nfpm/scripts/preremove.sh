#!/bin/sh
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Pre-removal script for agent-harbor packages.
# Removes the agent-harbor library path from the dynamic linker configuration.

# Remove library path configuration
rm -f /etc/ld.so.conf.d/agent-harbor.conf
ldconfig 2>/dev/null || true
