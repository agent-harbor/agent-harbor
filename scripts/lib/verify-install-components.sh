# shellcheck shell=bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# agent_harbor_component_mounts PACKAGE: the `docker run` volume arguments
# that put the component packages of an `agent-harbor` package file
# beside it in the container, at /pkg/components/, one argument per line.
#
# specs/Packaging.md § Package Hierarchy (PKG-AREQ10, BPP-M2p): `agent-harbor`
# depends on `agent-harbor-fs` and `agent-harbor-ai-tools` of its own version,
# so it cannot be installed from its file alone. The release and
# build-lightweight-packages.sh write the three files side by side, named
# alike: the component's file name is the package's with `agent-harbor`
# replaced by the component name, in every format
# (agent-harbor_<v>-1_<arch>.deb, agent-harbor-<v>-1.<arch>.rpm,
# agent-harbor-<v>-1-<arch>.pkg.tar.zst, agent-harbor_<v>-r1_<arch>.apk).
#
# In the .deb and .rpm, `agent-harbor` also depends on
# `agent-harbor-archive-keyring` of its own version (specs/Packaging.md § "The
# release key and its keyring package"). It is architecture-independent, so
# its file name ends in `_all.deb` or `.noarch.rpm` instead of the package's
# architecture: agent-harbor-archive-keyring_<v>-1_all.deb and
# agent-harbor-archive-keyring-<v>-1.noarch.rpm. In the Arch package and the
# .apk it depends on that format's keyring package (§ "Signed Arch and Alpine
# repositories"), architecture-independent as well:
# agent-harbor-keyring-<v>-1-any.pkg.tar.zst and
# agent-harbor-keys_<v>-r1_noarch.apk.
#
# The scripts/verify-*-install.sh checks install `/pkg/components/*` in the
# same package-manager command as the package itself. A missing component is
# an error naming the file looked for, never a silent install of fewer files.
# It prints errors to stderr and returns non-zero; it never exits the
# caller's shell.

agent_harbor_component_mounts() {
  local package_abs=$1
  local dir base component component_base
  dir=$(dirname "${package_abs}")
  base=$(basename "${package_abs}")
  case "${base}" in
  agent-harbor[_-][0-9]*) ;;
  *)
    printf 'agent-harbor package file name expected (agent-harbor_<version>... or agent-harbor-<version>...): %s\n' \
      "${base}" >&2
    return 1
    ;;
  esac
  local -a component_bases=()
  for component in agent-harbor-fs agent-harbor-ai-tools; do
    component_bases+=("${component}${base#agent-harbor}")
  done
  case "${base}" in
  *.deb)
    # agent-harbor_<v>-1_<arch>.deb -> agent-harbor-archive-keyring_<v>-1_all.deb
    component_base="${base#agent-harbor_}"
    component_bases+=("agent-harbor-archive-keyring_${component_base%_*.deb}_all.deb")
    ;;
  *.rpm)
    # agent-harbor-<v>-1.<arch>.rpm -> agent-harbor-archive-keyring-<v>-1.noarch.rpm
    component_base="${base#agent-harbor-}"
    component_bases+=("agent-harbor-archive-keyring-${component_base%.*.rpm}.noarch.rpm")
    ;;
  *.pkg.tar.zst)
    # agent-harbor-<v>-1-<arch>.pkg.tar.zst -> agent-harbor-keyring-<v>-1-any.pkg.tar.zst
    component_base="${base#agent-harbor-}"
    component_bases+=("agent-harbor-keyring-${component_base%-*.pkg.tar.zst}-any.pkg.tar.zst")
    ;;
  *.apk)
    # agent-harbor_<v>-r1_<arch>.apk -> agent-harbor-keys_<v>-r1_noarch.apk
    component_base="${base#agent-harbor_}"
    component_bases+=("agent-harbor-keys_${component_base%_*.apk}_noarch.apk")
    ;;
  esac
  for component_base in "${component_bases[@]}"; do
    component="${component_base%%[_-][0-9]*}"
    if [[ ! -f "${dir}/${component_base}" ]]; then
      printf 'agent-harbor depends on %s of its own version; not found beside it: %s\n' \
        "${component}" "${dir}/${component_base}" >&2
      return 1
    fi
    printf '%s\n' "-v" "${dir}/${component_base}:/pkg/components/${component_base}:ro"
  done
}
