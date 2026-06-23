#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# M12: build the SEPARATE admin-plane artifact.
#
# The hosted admin plane is a DISTINCT deployable + origin from the tenant WebUI
# (Platform-Commercial.md → "Admin plane separation"). Production does NOT serve
# `/admin/*` from inside the tenant WebUI bundle; it builds this standalone
# artifact (`webui/admin`) and serves it on a separate operator origin.
#
# This script builds that artifact into `webui/admin/dist`. It is the runnable
# counterpart of the milestone verification test
# `admin_plane_is_separate_artifact_and_rejects_tenant_creds`: the produced
# bundle is a different output tree from `webui/app/.output`, mounts only the
# admin pages, and carries the `AH_ADMIN_PLANE` define — so "the admin plane is a
# separate artifact" is a verified build, not an assumption.
#
# Usage:
#   scripts/webui-admin-build.sh
# Run inside the dev shell, e.g.:
#   direnv exec . scripts/webui-admin-build.sh

set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$REPO_ROOT"

log() { printf '\n\033[1;36m[admin-build] %s\033[0m\n' "$*"; }

log "building the SEPARATE admin-plane artifact (webui/admin → webui/admin/dist) ..."
yarn workspace @agent-harbor/webui-admin run build

OUT="$REPO_ROOT/webui/admin/dist"
if [[ ! -f "$OUT/index.html" ]]; then
  printf '\n\033[1;31m[admin-build] FAILED: %s/index.html was not produced\033[0m\n' "$OUT" >&2
  exit 1
fi

log "OK: admin artifact built at $OUT (distinct from the tenant WebUI output)"
