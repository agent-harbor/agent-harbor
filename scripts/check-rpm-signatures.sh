#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# check-rpm-signatures.sh KEY-FILE RPM...
#
# Refuse any .rpm that does not carry a valid OpenPGP signature made with a
# key in KEY-FILE (ASCII-armoured public keys). The release passes the
# archive keyring built from packaging/keys/ (the repository's
# agent-harbor-archive-keyring.asc, the bytes of the keyring package's
# /etc/pki/rpm-gpg/RPM-GPG-KEY-agent-harbor), never an export of the signing
# key. This is the release's gate for specs/Packaging.md § "RPM package
# signatures" and § "The release key and its keyring package": the YUM
# repository publishes only packages that a DNF client with gpgcheck=1,
# which trusts only the keyring package's keys, will accept.
#
# The packages are checked against an RPM database of their own, created in a
# temporary directory, into which only KEY-FILE is imported, so a key that the
# host's own RPM database or keyring happens to trust cannot make a package
# pass.
#
# `rpmkeys -K` exits 0 for a package with no signature at all and prints only
# "digests OK", so the exit status alone proves nothing: a package passes only
# when the output also says "signatures OK"
# (https://rpm-software-management.github.io/rpm/man/rpmkeys.8.html).
#
# Exit status: 0 when every package passes, 1 when any package is refused,
# 2 on a usage or setup error.

set -euo pipefail

usage() {
  echo "usage: $0 KEY-FILE RPM..." >&2
  exit 2
}

[[ $# -ge 2 ]] || usage
key_file="$1"
shift

[[ -f "${key_file}" ]] || {
  echo "check-rpm-signatures: no key file: ${key_file}" >&2
  exit 2
}
command -v rpmkeys >/dev/null 2>&1 || {
  echo "check-rpm-signatures: rpmkeys not found (enter the Nix dev shell)" >&2
  exit 2
}

db_dir="$(mktemp -d)"
trap 'rm -rf "${db_dir:?}"' EXIT

if ! rpmkeys --dbpath "${db_dir}" --import "${key_file}"; then
  echo "check-rpm-signatures: could not import ${key_file}" >&2
  exit 2
fi

refused=0
for rpm_file in "$@"; do
  if [[ ! -f "${rpm_file}" ]]; then
    echo "REFUSED ${rpm_file}: no such file" >&2
    refused=1
    continue
  fi
  # rpmkeys prints "<file>: digests signatures OK" for a package signed by an
  # imported key, "<file>: digests OK" for an unsigned one, and
  # "digests SIGNATURES NOT OK" (exit 1) for an unknown or bad signature.
  if output="$(rpmkeys --dbpath "${db_dir}" -K "${rpm_file}" 2>&1)" &&
    [[ "${output}" == *" signatures OK"* ]]; then
    echo "OK ${rpm_file}"
  else
    echo "REFUSED ${rpm_file}: ${output}" >&2
    refused=1
  fi
done

if [[ "${refused}" -ne 0 ]]; then
  echo "check-rpm-signatures: some packages are not signed with the key in ${key_file}" >&2
  exit 1
fi
