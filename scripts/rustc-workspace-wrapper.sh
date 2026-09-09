#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

set -euo pipefail

if (($# == 0)); then
  echo "rustc-workspace-wrapper: missing rustc command" >&2
  exit 64
fi

# Cargo includes the RUSTC_WORKSPACE_WRAPPER path in workspace-member artifact
# hashes. Keeping this no-op wrapper inside each checkout prevents a shared
# target directory from reusing binaries that embed another checkout's
# CARGO_MANIFEST_DIR, while dependencies remain shareable. `exec "$@"` also
# preserves Cargo's documented RUSTC_WRAPPER nesting: an outer wrapper receives
# this script, which in turn receives the real rustc as argv[1].
# https://doc.rust-lang.org/cargo/reference/environment-variables.html#environment-variables-cargo-reads
exec "$@"
