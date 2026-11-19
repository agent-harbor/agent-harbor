#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Package the portable and musl-static Linux CLI binaries into distributable
# tarballs. Expects the Nix build result symlinks to already exist in the CWD
# (result-agentharborfs-fuse-portable, result-agentharborfs-daemon-portable,
# result-agentharborfs-interpose-shim-portable, result-ah-portable,
# result-ah-fs-snapshots-daemon-portable, result-oq-portable,
# result-ah-mcp-connector-portable, result-llm-api-proxy-portable,
# result-ah-musl), i.e. run after the corresponding `just build-*portable*` /
# `just build-musl-ah` targets. Both
# tarballs ship `oq` (static musl) beside `ah`, which names it in AH_OQ_BIN for
# the processes it starts, and `ah-mcp-connector` (static musl), the built-in
# SaaS connector server the Connector Tool Gateway starts only from beside `ah`
# (decision S, specs/Department-SaaS-Connectors.md § The connector server).
# The portable tarball also carries `llm-api-proxy` (static musl), the capture
# proxy `ah agent start` looks for beside its own executable, and the approval
# polkit action (share/polkit-1/actions/org.agentharbor.approval.policy,
# APR-AREQ6 of specs/Interactive-Login-Requests.md), installed from the same
# source file as the nfpm packages. The agent-harbor/nixpkgs package
# repackages this tarball and installs all three from it.
# scripts/verify-portable-linux-tarball-contents.sh checks the layout.
#
# Usage: package-portable-linux-tarballs.sh <version> [arch]
#   version  Release version (no leading "v"), e.g. 0.4.0
#   arch     Target arch label for the filenames (default: x86_64)
set -euo pipefail

VERSION="${1:?usage: package-portable-linux-tarballs.sh <version> [arch]}"
ARCH="${2:-x86_64}"

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
# The one source of the approval polkit action, which the nfpm packages
# (${POLKIT_DIR} in packaging/nfpm/*.yaml) and nix/packages.nix install too.
polkit_policy="${repo_root}/packaging/linux/polkit/org.agentharbor.approval.policy"

portable_dir="agent-harbor-portable-${ARCH}-linux"
static_dir="agent-harbor-static-${ARCH}-linux"

echo "==> Portable tarball (${portable_dir})"
# Start from a clean tree: self-hosted runners do not wipe the workspace between
# runs, and a stale tarball dir would let `cp -r ah-lib share/ah-lib` succeed by
# accident (the `share/` parent must already exist) — masking missing setup.
rm -rf "${portable_dir}"
mkdir -p "${portable_dir}/bin" "${portable_dir}/lib" "${portable_dir}/share"
cp -L result-agentharborfs-fuse-portable/bin/agentharborfs-fuse "${portable_dir}/bin/"
cp -L result-agentharborfs-daemon-portable/bin/agentharborfs-daemon "${portable_dir}/bin/"
cp -L result-ah-portable/bin/ah "${portable_dir}/bin/"
cp -L result-oq-portable/bin/oq "${portable_dir}/bin/"
cp -L result-ah-mcp-connector-portable/bin/ah-mcp-connector "${portable_dir}/bin/"
cp -L result-llm-api-proxy-portable/bin/llm-api-proxy "${portable_dir}/bin/"
cp -L result-ah-fs-snapshots-daemon-portable/bin/ah-fs-snapshots-daemon "${portable_dir}/bin/"
cp -L result-agentharborfs-interpose-shim-portable/lib/libagentharborfs_interpose_shim.so "${portable_dir}/lib/"
# M3: bundle the ah-lib standard library.
cp -r ah-lib "${portable_dir}/share/ah-lib"
# APR-AREQ6: the approval polkit action, at the path polkit reads actions from
# relative to a prefix (<prefix>/share/polkit-1/actions/). polkitd lists that
# directory and reads the file as its own unprivileged user, so the modes are
# set explicitly: the release runners' umask (066; the 0.6.17 tarball has
# 0711 directories and 0400 files) would leave both unreadable to it.
install -d -m 0755 "${portable_dir}/share/polkit-1" "${portable_dir}/share/polkit-1/actions"
install -m 0644 "${polkit_policy}" \
  "${portable_dir}/share/polkit-1/actions/org.agentharbor.approval.policy"
echo "Binary types:"
file "${portable_dir}/bin/"*
file "${portable_dir}/lib/"*
tar -czvf "agent-harbor-portable-${VERSION}-${ARCH}-linux.tar.gz" "${portable_dir}"
ls -la "agent-harbor-portable-${VERSION}-${ARCH}-linux.tar.gz"
tar -tvf "agent-harbor-portable-${VERSION}-${ARCH}-linux.tar.gz"

# The musl-static tarball is only produced where a static `ah` was built
# (currently the x86_64 build-linux job). Skip it gracefully otherwise, e.g. on
# aarch64 which packages the portable tarball only.
if [[ -e result-ah-musl ]]; then
  echo "==> Static (musl) tarball (${static_dir})"
  rm -rf "${static_dir}"
  mkdir -p "${static_dir}/bin"
  cp -L result-ah-musl/bin/ah "${static_dir}/bin/"
  cp -L result-oq-portable/bin/oq "${static_dir}/bin/"
  cp -L result-ah-mcp-connector-portable/bin/ah-mcp-connector "${static_dir}/bin/"
  echo "Binary types:"
  file "${static_dir}/bin/"*
  tar -czvf "agent-harbor-static-${VERSION}-${ARCH}-linux.tar.gz" "${static_dir}"
  ls -la "agent-harbor-static-${VERSION}-${ARCH}-linux.tar.gz"
  tar -tvf "agent-harbor-static-${VERSION}-${ARCH}-linux.tar.gz"
else
  echo "==> Skipping musl-static tarball (result-ah-musl not present for ${ARCH})"
fi
