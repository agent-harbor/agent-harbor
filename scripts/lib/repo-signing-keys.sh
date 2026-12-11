# shellcheck shell=bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# The trusted keys of the APT and YUM repositories, shared by
# scripts/build-apt-repo.sh and scripts/build-yum-repo.sh (specs/Packaging.md
# § "The release key and its keyring package"; metacraft-dev-guidelines
# policies/package-repository-keys.md rules 5 and 7):
#
# - a repository is signed only with a key in the trusted keys directory
#   (packaging/keys/, one <FINGERPRINT>.asc file per key);
# - its root serves the keyring built from that directory, as
#   agent-harbor-archive-keyring.pgp (binary) and agent-harbor-archive-keyring.asc
#   (armoured), the same bytes the agent-harbor-archive-keyring package installs;
# - its signatures are checked against that keyring, never against an export
#   of the signing key, so a key the hosts do not trust cannot pass.
#
# Every function prints its errors to stderr and returns non-zero; none exits
# the caller's shell. Requires gpg (the signing key's keyring) on PATH, gpgv
# beside it or beside rpm's GnuPG (gnupg-tools.sh), and python3
# (scripts/archive_keyring.py).

REPO_KEYS_LIB_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=gnupg-tools.sh
source "${REPO_KEYS_LIB_DIR}/gnupg-tools.sh"
REPO_ARCHIVE_KEYRING="${REPO_KEYS_LIB_DIR}/../archive_keyring.py"
# The trusted keys the release uses; a test passes another directory.
REPO_DEFAULT_KEYS_DIR="$(cd "${REPO_KEYS_LIB_DIR}/../.." && pwd)/packaging/keys"
REPO_KEYRING_NAME="agent-harbor-archive-keyring"

# repo_signing_fingerprint KEY_ID: the primary-key fingerprint of the one
# secret key KEY_ID names in the signer's GnuPG keyring (GPG_KEY_ID may hold a
# fingerprint, a long key id or a user id). Fails unless exactly one secret key
# matches. `gpg --with-colons` prints an `fpr` record after each `sec` and
# `ssb` record (https://github.com/gpg/gnupg/blob/master/doc/DETAILS).
repo_signing_fingerprint() {
  local key_id="$1" listing fingerprints
  if ! listing="$(gpg --batch --with-colons --list-secret-keys -- "${key_id}" 2>/dev/null)"; then
    echo "no secret key matches ${key_id} in the signer's GnuPG keyring" >&2
    return 1
  fi
  fingerprints="$(printf '%s\n' "${listing}" | awk -F: '/^sec:/ { want = 1; next } want && /^fpr:/ { print $10; want = 0 }')"
  if [[ -z "${fingerprints}" || "$(printf '%s\n' "${fingerprints}" | wc -l)" -ne 1 ]]; then
    echo "${key_id} must name exactly one secret key; it names: ${fingerprints:-none}" >&2
    return 1
  fi
  printf '%s\n' "${fingerprints}"
}

# repo_require_trusted_signing_key KEYS_DIR KEY_ID: fail unless the key that
# KEY_ID names is one of the trusted keys in KEYS_DIR. The release refuses to
# sign with any other key, so a repository can never be signed with a key the
# keyring package does not install.
repo_require_trusted_signing_key() {
  local keys_dir="$1" key_id="$2" fingerprint
  fingerprint="$(repo_signing_fingerprint "${key_id}")" || return 1
  python3 -I "${REPO_ARCHIVE_KEYRING}" require-signing-key "${keys_dir}" "${fingerprint}"
}

# repo_write_served_keyring KEYS_DIR OUTPUT_DIR: write the keyring built from
# KEYS_DIR at the repository root, in both forms.
repo_write_served_keyring() {
  python3 -I "${REPO_ARCHIVE_KEYRING}" build "$1" "$2" >/dev/null
}

# repo_verify_signature KEYRING SIGNATURE [DATA]: verify an inline-signed file
# (InRelease) or a detached signature over DATA against the binary keyring
# KEYRING alone, with gpgv, the verifier apt itself runs for a `signed-by=`
# keyring (apt-key(8); https://manpages.debian.org/trixie/apt/apt-secure.8.en.html).
repo_verify_signature() {
  local keyring signature="$2" gpgv
  keyring="$(cd "$(dirname "$1")" && pwd)/$(basename "$1")"
  shift 2
  if ! gpgv="$(gnupg_tool gpgv)"; then
    echo "gpgv not found beside gpg or rpm's GnuPG" >&2
    return 1
  fi
  if ! "${gpgv}" --keyring "${keyring}" "${signature}" "$@" 2>&1; then
    echo "${signature} does not verify against ${keyring}" >&2
    return 1
  fi
}
