#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Host-side cert export for the dev-vm prepare pipeline.
#
# Reads the operator's Apple Development identity (and matching private
# key) out of their macOS login keychain and writes a single-identity
# PKCS#12 file the guest can import. Single-identity is mandatory
# because rcodesign signs with the FIRST identity in the .p12 — the
# multi-identity bundle that `security export` produces by default
# would pick (typically) the Developer ID cert, which is the wrong
# one for FSKit extension signing.
#
# Outputs (under $AH_DEV_VM_CERT_OUT_DIR, default /tmp/ah-dev-vm-cert-export):
#   apple-dev.p12              single-identity PKCS#12
#   apple-dev.p12.password     freshly-generated random password (16 hex)
#   wwdr.cer                   Apple WWDR G3 intermediate (cached)
#   <profile>.provisionprofile copy of the operator's profile

set -euo pipefail

OUT_DIR="${AH_DEV_VM_CERT_OUT_DIR:-/tmp/ah-dev-vm-cert-export}"

# Pull config defaults from the operator's user env, in the same order
# the project's Justfile + check-macos-codesign.sh resolve them.
_load_user_env() {
  local user_env="${HOME}/.config/agent-harbor-dev/env"
  if [[ -f "$user_env" ]]; then
    # shellcheck disable=SC1090
    source <(grep -E '^(CODESIGN_IDENTITY|APPLE_PROVISIONING_PROFILE)=' "$user_env")
  fi
}
_load_user_env

CODESIGN_IDENTITY_SHA1="${CODESIGN_IDENTITY:-}"
PROVISIONING_PROFILE_NAME="${APPLE_PROVISIONING_PROFILE:-Agent_Harbor_Development}"

# Public entry point. Returns 0 + writes files; prints the p12 password
# to stdout (also saved to apple-dev.p12.password).
export_single_identity_p12() {
  if [[ -z "$CODESIGN_IDENTITY_SHA1" ]]; then
    echo "error: CODESIGN_IDENTITY not set." >&2
    echo "       Set it in ~/.config/agent-harbor-dev/env (or run 'just user-setup')," >&2
    echo "       or pass CODESIGN_IDENTITY=<sha1> in the env." >&2
    return 1
  fi

  mkdir -p "$OUT_DIR"
  chmod 700 "$OUT_DIR"

  # Cache hit: re-use a recent export if all inputs are unchanged.
  local fingerprint
  fingerprint=$(printf '%s|%s' "$CODESIGN_IDENTITY_SHA1" "$PROVISIONING_PROFILE_NAME" |
    shasum -a 256 | awk '{print $1}' | cut -c1-12)
  local stamp="$OUT_DIR/.fingerprint"
  if [[ -f "$OUT_DIR/apple-dev.p12" &&
    -f "$OUT_DIR/apple-dev.p12.password" &&
    -f "$OUT_DIR/wwdr.cer" &&
    -f "$OUT_DIR/${PROVISIONING_PROFILE_NAME}.provisionprofile" &&
    -f "$stamp" &&
    "$(cat "$stamp")" == "$fingerprint" ]]; then
    cat "$OUT_DIR/apple-dev.p12.password"
    return 0
  fi

  local login_kc="$HOME/Library/Keychains/login.keychain-db"
  if [[ ! -f "$login_kc" ]]; then
    echo "error: login keychain not found at $login_kc" >&2
    return 1
  fi
  if ! security find-identity -v -p codesigning "$login_kc" 2>/dev/null |
    grep -q "$CODESIGN_IDENTITY_SHA1"; then
    echo "error: identity $CODESIGN_IDENTITY_SHA1 not in login keychain. Available:" >&2
    security find-identity -v -p codesigning "$login_kc" >&2 || true
    return 1
  fi

  cd "$OUT_DIR"
  rm -f all-identities.p12 all-certs.pem all-keys.pem cert_* key_* apple_dev_key.pem
  trap 'rm -f "$OUT_DIR"/cert_* "$OUT_DIR"/key_* "$OUT_DIR"/all-certs.pem "$OUT_DIR"/all-keys.pem "$OUT_DIR"/apple_dev_key.pem "$OUT_DIR"/all-identities.p12' EXIT

  echo ">>> Exporting all codesigning identities from login keychain..." >&2
  local intermediate_pw=vmimport
  security export -k "$login_kc" -t identities -f pkcs12 \
    -P "$intermediate_pw" -o "$OUT_DIR/all-identities.p12"

  openssl pkcs12 -legacy -in all-identities.p12 -nokeys \
    -passin "pass:$intermediate_pw" -out all-certs.pem 2>/dev/null
  openssl pkcs12 -legacy -in all-identities.p12 -nocerts \
    -passin "pass:$intermediate_pw" -passout pass:tmppass \
    -out all-keys.pem 2>/dev/null

  csplit -s -z -f cert_ all-certs.pem '/-----BEGIN CERTIFICATE-----/' '{*}' >/dev/null
  csplit -s -z -f key_ all-keys.pem '/-----BEGIN ENCRYPTED PRIVATE KEY-----/' '{*}' >/dev/null

  local target_cert=""
  for cf in cert_*; do
    [[ -s "$cf" ]] || continue
    local fp
    fp=$(openssl x509 -in "$cf" -noout -fingerprint 2>/dev/null |
      awk -F= '{print $2}' | tr -d ':')
    if [[ "$fp" == "$CODESIGN_IDENTITY_SHA1" ]]; then
      target_cert="$cf"
      break
    fi
  done
  if [[ -z "$target_cert" ]]; then
    echo "error: no PEM cert in export matches SHA1 $CODESIGN_IDENTITY_SHA1" >&2
    return 1
  fi

  local target_modulus target_key=""
  target_modulus=$(openssl x509 -in "$target_cert" -noout -modulus | shasum -a 1 | awk '{print $1}')
  for kf in key_*; do
    [[ -s "$kf" ]] || continue
    local km
    km=$(openssl rsa -in "$kf" -passin pass:tmppass -noout -modulus 2>/dev/null |
      shasum -a 1 | awk '{print $1}')
    if [[ "$km" == "$target_modulus" ]]; then
      target_key="$kf"
      break
    fi
  done
  if [[ -z "$target_key" ]]; then
    echo "error: could not find key matching cert's modulus" >&2
    return 1
  fi

  openssl rsa -in "$target_key" -passin pass:tmppass -out apple_dev_key.pem 2>/dev/null

  local new_pw
  new_pw=$(openssl rand -hex 16)
  echo -n "$new_pw" >apple-dev.p12.password
  chmod 600 apple-dev.p12.password
  openssl pkcs12 -export -inkey apple_dev_key.pem -in "$target_cert" \
    -out apple-dev.p12 -password "pass:$new_pw" -legacy 2>/dev/null
  chmod 600 apple-dev.p12

  # WWDR intermediate (cached)
  if [[ ! -f wwdr.cer ]]; then
    echo ">>> Fetching Apple WWDR G3 intermediate cert..." >&2
    curl -fsSL -o wwdr.cer https://www.apple.com/certificateauthority/AppleWWDRCAG3.cer
  fi

  # Provisioning profile
  local profile_dir="$HOME/Library/MobileDevice/Provisioning Profiles"
  local profile_src="$profile_dir/${PROVISIONING_PROFILE_NAME}.provisionprofile"
  if [[ ! -f "$profile_src" ]]; then
    echo "error: provisioning profile not at $profile_src. Available:" >&2
    ls "$profile_dir" >&2
    return 1
  fi
  cp -f "$profile_src" "$OUT_DIR/${PROVISIONING_PROFILE_NAME}.provisionprofile"
  chmod 600 "$OUT_DIR/${PROVISIONING_PROFILE_NAME}.provisionprofile"

  echo "$fingerprint" >"$stamp"
  echo ">>> Cert export ready in $OUT_DIR (apple-dev.p12, wwdr.cer, ${PROVISIONING_PROFILE_NAME}.provisionprofile)" >&2
  printf '%s' "$new_pw"
}

# Allow standalone invocation for debugging.
if [[ "${BASH_SOURCE[0]}" == "${0}" ]]; then
  export_single_identity_p12
fi
