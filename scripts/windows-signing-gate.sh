#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Decides whether a Windows release job signs its installers, and refuses a
# release tag that would publish them unsigned while signing is configured
# (specs/Packaging.md, Windows Packaging, Code Signing; IS-M11).
#
# Signing is configured by six repository secrets, passed in the environment:
#   AZURE_CODE_SIGNING_ENDPOINT AZURE_CODE_SIGNING_NAME AZURE_CERT_PROFILE_NAME
#   AZURE_TENANT_ID AZURE_CLIENT_ID AZURE_CLIENT_SECRET
# and AH_RELEASE_TAG_RUN=true marks a run that publishes a release (a v* tag
# push, not a dry run).
#
#   tag run, all six set        -> sign, required (the job fails unless every
#                                  installer then verifies Valid and timestamped)
#   tag run, some but not all   -> FAIL: the release would skip signing
#   tag run, none set           -> no signing, with a warning: no signing
#                                  certificate exists yet (the IS-M11 gap), so the
#                                  installers are unsigned and are not published
#                                  on downloads.agent-harbor.com
#   any other run (dry runs, dispatches without publishing): as before IS-M11,
#                                  sign exactly when AZURE_CODE_SIGNING_ENDPOINT is set
#
# Writes sign=<true|false> and required=<true|false> to $GITHUB_OUTPUT (or
# stdout without it). Exit status 1 refuses the run.

set -euo pipefail

names=(AZURE_CODE_SIGNING_ENDPOINT AZURE_CODE_SIGNING_NAME AZURE_CERT_PROFILE_NAME AZURE_TENANT_ID AZURE_CLIENT_ID AZURE_CLIENT_SECRET)
set_names=()
missing=()
for n in "${names[@]}"; do
  if [[ -n "${!n:-}" ]]; then set_names+=("$n"); else missing+=("$n"); fi
done

emit() {
  local out="${GITHUB_OUTPUT:-/dev/stdout}"
  printf 'sign=%s\nrequired=%s\n' "$1" "$2" >>"$out"
}

if [[ "${AH_RELEASE_TAG_RUN:-false}" == "true" ]]; then
  if [[ "${#set_names[@]}" -eq "${#names[@]}" ]]; then
    echo "Windows signing is configured: this release signs its installers, and fails unless every one verifies."
    emit true true
    exit 0
  fi
  if [[ "${#set_names[@]}" -gt 0 ]]; then
    echo "::error::Windows signing is partly configured (missing: ${missing[*]}), so this release would publish unsigned installers. Set every secret (docs/contributors/how-to-add-windows-signing-secrets.md) or remove them all."
    exit 1
  fi
  echo "::warning::No Windows signing secrets are configured: no signing certificate exists yet. The Windows installers of this release are unsigned, and are not published on downloads.agent-harbor.com, so the Windows install script cannot install it (docs/contributors/how-to-add-windows-signing-secrets.md)."
  emit false false
  exit 0
fi

if [[ -n "${AZURE_CODE_SIGNING_ENDPOINT:-}" ]]; then emit true false; else emit false false; fi
