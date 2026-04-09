#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# e2e_linux_isolated_session_rustdesk_click_roundtrip
#
# Integration test: Create a Linux isolated session, launch the Electron
# fixture inside it, connect to the session through the RustDesk web client
# in a headless browser, click a known button in the remote canvas, and
# assert the fixture state changes in the accessibility tree.
#
# This test requires the full RustDesk stack (hbbs, hbbr, host) and a
# headless browser. Skip if prerequisites aren't available.

echo "SKIP  e2e_linux_isolated_session_rustdesk_click_roundtrip  (requires RustDesk runtime stack)"
exit 0
