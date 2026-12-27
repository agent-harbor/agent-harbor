#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Print the update feed a Windows build bakes into ah-update-helper.exe
# (AH_WINDOWS_UPDATE_FEED; specs/Packaging.md, "Windows Updates"):
#
#   https://downloads.agent-harbor.com/windows                     a release tag's build
#   https://downloads.agent-harbor.com/_staging/<run id>/windows   every other CI build
#   https://downloads.agent-harbor.com/_staging/local/windows      a build outside CI
#
# Only AH_RELEASE_TAG_RUN=true selects the published feed: the variable the
# Windows release jobs compute for the signing gate (a vX.Y.Z tag, not a dry
# run, not a republish). A dry run dispatched with stage_windows_feed uploads its
# unsigned MSI to the staging feed of its own run
# (scripts/upload-windows-cloudflare.sh --staging-run-id); any other dry run
# leaves that feed empty. A dry
# run's app updates from what that run published and never from windows/.
# Pinned by tests/windows_update_contract_test.py.
#
# Usage: AH_RELEASE_TAG_RUN=<true|false> GITHUB_RUN_ID=<id> scripts/windows-update-feed.sh [--github-env]
#
# Prints the feed; with --github-env it also appends
# AH_WINDOWS_UPDATE_FEED=<feed> to $GITHUB_ENV, so the job's later steps (the
# build, and the check of the built helper) see it. This is the only place a
# workflow sets the variable.

set -euo pipefail

base="https://downloads.agent-harbor.com"
if [[ "${AH_RELEASE_TAG_RUN:-false}" == true ]]; then
  feed="${base}/windows"
else
  run="${GITHUB_RUN_ID:-local}"
  if ! [[ "$run" =~ ^[A-Za-z0-9_-]+$ ]]; then
    echo "windows-update-feed: GITHUB_RUN_ID must be letters, digits, '-' and '_' (got '${run}')" >&2
    exit 1
  fi
  feed="${base}/_staging/${run}/windows"
fi
echo "$feed"
case "${1:-}" in
"") ;;
--github-env)
  [[ -n "${GITHUB_ENV:-}" ]] || {
    echo "windows-update-feed: --github-env needs GITHUB_ENV" >&2
    exit 1
  }
  echo "AH_WINDOWS_UPDATE_FEED=${feed}" >>"$GITHUB_ENV"
  ;;
*)
  echo "windows-update-feed: unknown argument $1" >&2
  exit 2
  ;;
esac
