#!/bin/sh
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Pre-removal script for agent-harbor packages.
#
# Note: Core binaries are statically linked, so no cleanup is needed.

# Clean up any legacy ld.so.conf file from older package versions
rm -f /etc/ld.so.conf.d/agent-harbor.conf 2>/dev/null || true

exit 0
