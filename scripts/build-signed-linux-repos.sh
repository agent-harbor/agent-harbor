#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Build and sign the APT and YUM repositories with the release key, which is
# on the runner only while this script runs (specs/Packaging.md § "The release
# key and its keyring package"). release.yml calls it twice with the same
# secrets: in build-and-upload-repos, and in a dry run in
# verify-linux-repo-signing, so a dry run proves the release's own code.
#
# Usage:
#   ./scripts/build-signed-linux-repos.sh [--keys-dir DIR] PACKAGES APT_REPO YUM_REPO
#   ./scripts/build-signed-linux-repos.sh --remove-key
#
# The key is imported into a GnuPG home of its own under RUNNER_TEMP, never
# into the user's. The script stops before it signs anything unless that key,
# and the key GPG_KEY_ID names, is one of the trusted keys (--keys-dir,
# default packaging/keys); it then prints the expected and the found
# fingerprint. Both build scripts verify what they signed against the keyring
# of the trusted keys. The key is removed when the script ends, also on a
# failure. --remove-key does only that, for a step that runs after the
# script was killed.
#
# Environment: GPG_SIGNING_KEY (base64 of the secret key), GPG_KEY_ID,
# GPG_PASSPHRASE (may be empty), RUNNER_TEMP.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
SIGNING_HOME="${RUNNER_TEMP:?}/repo-signing"

remove_key() {
  [[ -e "${SIGNING_HOME}" ]] || return 0
  # The agent holds the key and its passphrase in memory.
  gpgconf --homedir "${SIGNING_HOME}" --kill gpg-agent || true
  rm -rf "${SIGNING_HOME:?}"
}

if [[ "${1:-}" == "--remove-key" ]]; then
  remove_key
  exit 0
fi

keys_dir="${SCRIPT_DIR}/../packaging/keys"
if [[ "${1:-}" == "--keys-dir" ]]; then
  keys_dir="${2:?}"
  shift 2
fi
if [[ $# -ne 3 ]]; then
  echo "usage: $0 [--keys-dir DIR] PACKAGES APT_REPO YUM_REPO" >&2
  exit 2
fi
packages="$1" apt_repo="$2" yum_repo="$3"

# Kept in this shell only: no program started below inherits them.
signing_key="${GPG_SIGNING_KEY:?}" key_id="${GPG_KEY_ID:?}" passphrase="${GPG_PASSPHRASE:-}"
unset GPG_SIGNING_KEY GPG_PASSPHRASE

trap remove_key EXIT
remove_key
mkdir -m 700 "${SIGNING_HOME}"
export GNUPGHOME="${SIGNING_HOME}"
# reprepro and rpmsign ask gpg-agent for the passphrase and cannot be given
# one, so it is preset in the agent.
echo "allow-preset-passphrase" >"${GNUPGHOME}/gpg-agent.conf"

# No here-string: bash writes a long one to a temporary file.
if ! printf '%s\n' "${signing_key}" | base64 -d | gpg --batch --quiet --import; then
  echo "::error::GPG_SIGNING_KEY is not a base64-encoded GnuPG key" >&2
  exit 1
fi
unset signing_key

# Primary-key fingerprints of the imported secret keys, or of the one named.
fingerprints() {
  gpg --batch --with-colons --list-secret-keys -- "$@" 2>/dev/null |
    sed -n '/^sec:/,/^fpr:/s/^fpr:*\([0-9A-F]*\):*$/\1/p'
}

# In groups of four: GitHub replaces a log text that equals a secret, and
# GPG_KEY_ID usually is the full fingerprint. Fingerprints are public.
grouped() {
  if [[ -z "$1" ]]; then
    echo "none"
  else
    sed 's/..../& /g; s/ $//' <<<"$1" | paste -sd, -
  fi
}

expected="$(python3 -I "${SCRIPT_DIR}/archive_keyring.py" fingerprints "${keys_dir}")"
found="$(fingerprints)"
named="$(fingerprints "${key_id}" || true)"
echo "Release signing key: expected $(grouped "${expected}"); found $(grouped "${found}")"
if [[ "${found}" == *$'\n'* ]]; then
  echo "::error::GPG_SIGNING_KEY must hold exactly one key: found $(grouped "${found}")" >&2
  exit 1
fi
if [[ -z "${found}" ]] || ! grep -qxF -- "${found}" <<<"${expected}"; then
  echo "::error::GPG_SIGNING_KEY does not hold the key packaging/keys/ names: expected $(grouped "${expected}"), found $(grouped "${found}")" >&2
  exit 1
fi
if [[ "${named}" != "${found}" ]]; then
  echo "::error::GPG_KEY_ID does not name the key in GPG_SIGNING_KEY: expected $(grouped "${found}"), found $(grouped "${named}")" >&2
  exit 1
fi

preset="$(gpgconf --list-dirs libexecdir)/gpg-preset-passphrase"
if [[ -n "${passphrase}" ]]; then
  gpg --batch --with-colons --with-keygrip --list-secret-keys -- "${found}" |
    sed -n 's/^grp:*\([0-9A-F]*\):*$/\1/p' |
    while IFS= read -r keygrip; do
      "${preset}" --preset "${keygrip}" <<<"${passphrase}"
    done
fi
unset passphrase

export GPG_KEY_ID="${found}"
"${SCRIPT_DIR}/build-apt-repo.sh" --keys-dir "${keys_dir}" -i "${packages}" -o "${apt_repo}"
"${SCRIPT_DIR}/build-yum-repo.sh" --keys-dir "${keys_dir}" -i "${packages}" -o "${yum_repo}"
