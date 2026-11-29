# shellcheck shell=bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# agent_harbor_component_mounts PACKAGE: the `docker run` volume arguments
# that put the two component packages of an `agent-harbor` package file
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
  for component in agent-harbor-fs agent-harbor-ai-tools; do
    component_base="${component}${base#agent-harbor}"
    if [[ ! -f "${dir}/${component_base}" ]]; then
      printf 'agent-harbor depends on %s of its own version; not found beside it: %s\n' \
        "${component}" "${dir}/${component_base}" >&2
      return 1
    fi
    printf '%s\n' "-v" "${dir}/${component_base}:/pkg/components/${component_base}:ro"
  done
}
