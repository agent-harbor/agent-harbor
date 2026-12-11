#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Check, on Linux, that Windows installers carry Agent Harbor's Authenticode
# signature: `osslsigncode verify` must confirm the signature (the chain
# reaches one of the given roots and the digest matches the bytes), the
# signer certificate's subject O= must be the publisher's, and the signature
# must carry a timestamp that verifies (without one the signature stops
# validating when the short-lived signing certificate expires).
#
# The release's publish job runs this on the MSIs it is about to put on
# channel 3, before computing their SHA256SUMS, and `republish_tag` on the
# tag's MSIs from its GitHub release (specs/Packaging.md, "Code Signing";
# BPP-M2u row (h)). The organization is the one install/install.ps1 checks
# ($AhPublisherOrganization), pinned equal by
# tests/verify_windows_msi_authenticode_test. The identity EKU is not checked
# here: osslsigncode does not report it, and the install script and the
# updater check it on Windows.
#
# Usage:
#   scripts/verify-windows-msi-authenticode.sh --ca-file <roots.pem> [--organization <O>] [--if-signed] <file>...
#
# --ca-file       PEM roots the signing and timestamping chains must reach.
#                 The release passes
#                 scripts/windows-signing/microsoft-identity-verification-root-2020.pem,
#                 the root of Azure Artifact Signing's certificates and of its
#                 timestamps.
# --organization  the signer's expected O= (default: the publisher's).
# --if-signed     when no file carries any signature, say so and exit 3
#                 instead of failing: a release that was never signed (no
#                 certificate existed) has nothing to republish on channel 3.
#                 A signed file among them makes every file subject to the
#                 full check.
#
# Prints "ok: <file>: ..." or "FAIL: <file>: <reason>" per file. Exit status:
# 0 every file passed, 1 one or more failed, 2 usage error, 3 (--if-signed
# only) none of the files is signed.
# https://github.com/mtrojnar/osslsigncode

set -uo pipefail

DEFAULT_ORGANIZATION="Schelling Point Labs Inc"

usage() { sed -n '/^# Usage:/,/^# Prints/p' "$0" | sed -e '$d' -e 's/^# \{0,1\}//'; }

ca_file=""
organization="$DEFAULT_ORGANIZATION"
if_signed=false
files=()
while [[ $# -gt 0 ]]; do
  case "$1" in
  --ca-file)
    ca_file="${2:-}"
    shift 2 || break
    ;;
  --organization)
    organization="${2:-}"
    shift 2 || break
    ;;
  --if-signed)
    if_signed=true
    shift
    ;;
  -h | --help)
    usage
    exit 0
    ;;
  --)
    shift
    files+=("$@")
    break
    ;;
  -*)
    usage >&2
    echo "verify-windows-msi-authenticode: unknown option $1" >&2
    exit 2
    ;;
  *)
    files+=("$1")
    shift
    ;;
  esac
done
if [[ -z "$ca_file" || ${#files[@]} -eq 0 || -z "$organization" ]]; then
  usage >&2
  exit 2
fi
if [[ ! -f "$ca_file" ]]; then
  echo "verify-windows-msi-authenticode: no such CA file: $ca_file" >&2
  exit 2
fi
command -v osslsigncode >/dev/null 2>&1 || {
  echo "verify-windows-msi-authenticode: osslsigncode is required (the dev shell has it)" >&2
  exit 2
}

# The O= of the primary signer: the first "Subject:" after "Signer's
# certificate:" in osslsigncode's report. osslsigncode 2.9 prints OpenSSL's
# one-line form (/C=US/O=Schelling Point Labs Inc/CN=...), 2.10 and later
# RFC 2253 (CN=...,O=Schelling Point Labs Inc,C=US, with "," in a value
# escaped as "\,"); both are read.
signer_organization() {
  local subject
  subject="$(awk '/^Signer.s certificate:/ {s = 1; next}
       s && /Subject:/ { sub(/^[ \t]*Subject:[ \t]*/, ""); print; exit }' "$1")"
  if [[ "$subject" == /* ]]; then
    tr '/' '\n' <<<"$subject" | sed -n 's/^O=//p' | head -n 1
  else
    sed 's/\\,/\x01/g' <<<"$subject" | tr ',' '\n' | sed -n 's/^ *O=//p' | head -n 1 | tr '\001' ','
  fi
}

if [[ "$if_signed" == true ]]; then
  any_signed=false
  sigdir="$(mktemp -d)"
  for f in "${files[@]}"; do
    # extract-signature refuses to write over an existing file.
    if [[ -f "$f" ]] && osslsigncode extract-signature -in "$f" -out "${sigdir}/signature" >/dev/null 2>&1; then
      any_signed=true
    fi
    rm -f -- "${sigdir}/signature"
  done
  rmdir -- "$sigdir"
  if [[ "$any_signed" == false ]]; then
    echo "unsigned: none of ${files[*]} carries a signature"
    exit 3
  fi
fi

failed=0
for f in "${files[@]}"; do
  report="$(mktemp)"
  if [[ ! -f "$f" ]]; then
    echo "FAIL: $f: no such file"
    failed=1
    rm -f -- "$report"
    continue
  fi
  osslsigncode verify -in "$f" -CAfile "$ca_file" -TSA-CAfile "$ca_file" >"$report" 2>&1
  rc=$?
  org="$(signer_organization "$report")"
  if [[ $rc -ne 0 ]] || ! grep -q '^Signature verification: ok$' "$report"; then
    echo "FAIL: $f: the signature is not verified (osslsigncode exit ${rc}: $(grep -m1 -E 'MISMATCH|verification: failed|No signature|Failed|error' "$report" | tr -s '\t ' ' '))"
    failed=1
  elif [[ "$org" != "$organization" ]]; then
    echo "FAIL: $f: signed by O=${org:-none}, not O=${organization}"
    failed=1
  elif ! grep -q '^Timestamp Server Signature verification: ok$' "$report"; then
    echo "FAIL: $f: the signature has no verified timestamp"
    failed=1
  else
    echo "ok: $f: signed by O=${org}, timestamped"
  fi
  rm -f -- "$report"
done
exit "$failed"
