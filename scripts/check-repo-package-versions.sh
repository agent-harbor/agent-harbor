#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
# cspell:words nullglob dotglob
#
# Refuse to build a package repository from files that are not the release.
#
# Usage: scripts/check-repo-package-versions.sh <package-dir> <version>
#
# Every .deb, .rpm, .apk and .pkg.tar.zst file in <package-dir> must carry
# exactly <version> (no leading `v`) in its format's slot of the file name.
# Other files (an AppImage, update metadata) are not repository input: they are
# reported and ignored.
#
#   deb   <name>_<version>[-<rev>]_<arch>.deb
#   rpm   <name>-<version>[-<rel>].<arch>.rpm
#   apk   <name>_<version>-r<rel>_<arch>.apk
#   arch  <name>-<version>-<rel>-<arch>.pkg.tar.zst
#
# Why: the repositories are rebuilt from whatever the build jobs uploaded, and
# `rclone sync` makes the bucket match the result, so one stray file is
# published. v0.6.17's APT and YUM repositories carried `agent-harbor` and
# `agent-harbor-fs` at 1.0 because the Nix bundler's placeholder-version
# packages were in the input; package managers rank 1.0 above 0.6.17, so
# `apt install agent-harbor` installed the stale bundle (specs/Packaging.md,
# PKG-AREQ1; channel probe `apt` and `yum`). Failing here names the file
# before any repository is built or uploaded.
#
# Exit status: 0 all packages are the release; 1 a package is not (each is named
# on stderr) or the directory holds no package; 2 usage error.
set -euo pipefail

usage() {
  echo "usage: ${0##*/} <package-dir> <version>" >&2
  exit 2
}

[[ $# -eq 2 ]] || usage
dir="$1"
version="$2"

# The version ends up in patterns: accept a plain release version only.
if [[ ! "${version}" =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.]+)?$ ]]; then
  echo "error: '${version}' is not a release version like 1.2.3 (no leading v)" >&2
  exit 2
fi
if [[ ! -d "${dir}" ]]; then
  echo "error: '${dir}' is not a directory" >&2
  exit 2
fi

# Escape the regex metacharacters a version can contain.
v="${version//./\\.}"

bad=0
count=0
shopt -s nullglob dotglob
for path in "${dir}"/*; do
  name="${path##*/}"
  case "${name}" in
  *.deb) re="^[^_]+_${v}(-[0-9]+)?_[A-Za-z0-9]+\\.deb$" ;;
  *.rpm) re="^.+-${v}(-[0-9]+)?\\.[A-Za-z0-9_]+\\.rpm$" ;;
  *.apk) re="^[^_]+_${v}-r[0-9]+_[A-Za-z0-9_]+\\.apk$" ;;
  *.pkg.tar.zst) re="^.+-${v}-[0-9]+-[A-Za-z0-9_]+\\.pkg\\.tar\\.zst$" ;;
  *)
    echo "note: ${name}: not a repository package, ignored" >&2
    continue
    ;;
  esac
  count=$((count + 1))
  if [[ ! "${name}" =~ ${re} ]]; then
    echo "error: ${name}: not version ${version}; a repository built from it would outrank or mix with the release" >&2
    bad=$((bad + 1))
  fi
done

if [[ "${count}" -eq 0 ]]; then
  echo "error: ${dir} holds no packages" >&2
  exit 1
fi
if [[ "${bad}" -ne 0 ]]; then
  echo "error: ${bad} of ${count} file(s) in ${dir} are not the ${version} release" >&2
  exit 1
fi
echo "ok: all ${count} package file(s) in ${dir} are version ${version}"
