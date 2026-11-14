#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Sign a Nix-built `ah` package with the team's Apple signing identity, so
# the macOS Keychain stops binding the device CA key to one build.
#
# Why (decision Q108, specs/Remote-LLM-Proxy-Trust.md § Keychain access after
# an upgrade): a Keychain item is held in the partition of the binary that
# created it. securityd gives a binary signed with an Apple development or
# Developer ID identity the partition `teamid:<team>`, which every later build
# signed by the team shares; anything else signed (every Nix build is signed
# ad hoc by the linker) gets `cdhash:<cdhash>`, which every rebuild changes.
#   https://github.com/apple-oss-distributions/Security/blob/main/securityd/src/clientid.cpp
#
# A Nix build cannot be signed in its sandbox (no signing key) and its output
# cannot be changed afterwards, so this runs on the Mac, after the build, and
# installs a signed copy outside the store:
#
#   <install-root>/<store-name>/   the output's files, dereferenced, with every
#                                  Mach-O executable in bin/ signed, and the
#                                  makeWrapper script bin/ah rewritten to exec
#                                  the signed bin/.ah-wrapped
#   <install-root>/current         -> <store-name>
#
# The copy keeps the output's absolute references into the Nix store (the
# ONNX Runtime rpath, the sandbox tools); an indirect GC root
# (<store-name>/.source-gcroot) keeps the output, and so its closure, alive.
#
# The identity is the one the FSKit build signs with: CODESIGN_IDENTITY in
# ~/.config/agent-harbor-dev/env (`just user-setup`), and optionally the
# keychain in CODESIGN_KEYCHAIN. This script reads no password and unlocks
# no keychain: the keychain holding the identity must already be unlocked
# (a session at the Mac's screen, or one the operator unlocked).
#
# No secure timestamp is requested (`--timestamp=none`, as Xcode signs
# development builds): neither the Keychain partition nor the access list's
# designated requirement depends on one, macOS does not consider certificate
# expiry when it checks a code signature unless asked to
# (kSecCSConsiderExpiration), and `--timestamp` would make every signing
# depend on Apple's timestamp server being reachable. Only notarization
# needs it, and this copy is never notarized.
#
# The hardened runtime is NOT enabled: it turns on library validation, under
# which `ah` could not load the ad-hoc-signed ONNX Runtime dylib it links from
# the Nix store. Neither the Keychain partition nor the daemon's same-team
# peer check needs it; notarization (not needed for a binary that is never
# quarantined) would.

set -euo pipefail

readonly CODESIGN_BIN="${AH_MACOS_CODESIGN_BIN:-/usr/bin/codesign}"
readonly SECURITY_BIN="${AH_MACOS_SECURITY_BIN:-/usr/bin/security}"
readonly NIX_STORE_BIN="${AH_NIX_STORE_BIN:-nix-store}"
readonly IDENTIFIER_PREFIX="com.agentharbor."

# The certificate kinds whose leaf satisfies securityd's `developmentOrDevIDReq`
# (Developer ID Application; Mac Development, which "Apple Development" and the
# older "Mac Developer" certificates carry; not yet confirmed on a Mac, see
# verification step 12 of the spec). Others (a self-signed
# certificate, an iOS-only one) would leave the binary in a cdhash: partition.
readonly TEAM_IDENTITY_KINDS='"(Developer ID Application|Apple Development|Mac Developer): '

usage() {
  cat <<'USAGE'
Usage: sign-macos-cli.sh --source <ah package output> [options]

Copy a Nix-built `ah` package out of the store, sign its Mach-O executables
with the team's Apple signing identity, and install the copy as
<install-root>/current.

Options:
  --source PATH        The package output (a /nix/store path or a `result` link).
  --install-root DIR   Where signed copies are installed.
                       Default: ${XDG_DATA_HOME:-~/.local/share}/agent-harbor/signed-cli
  --identity ID        The signing identity (SHA-1 or name). Default: $CODESIGN_IDENTITY
  --keychain PATH      The keychain holding it. Default: $CODESIGN_KEYCHAIN (optional)
  --team TEAM          Refuse unless the signature's TeamIdentifier is TEAM.
                       Default: $APPLE_DEVELOPMENT_TEAM (optional)
  --dry-run            Check the source and the identity, print what would be
                       signed and installed, change nothing.
  -h, --help           This text.
USAGE
}

die() {
  printf 'sign-macos-cli: %s\n' "$*" >&2
  exit 1
}

# Print a command as it would run (dry run) or run it.
run() {
  if [[ "$dry_run" == "true" ]]; then
    printf '+'
    printf ' %q' "$@"
    printf '\n'
  else
    "$@"
  fi
}

# Whether the file starts with a Mach-O or universal-binary magic number.
#   https://developer.apple.com/documentation/kernel/mach-o
is_macho() {
  local magic
  [[ -f "$1" ]] || return 1
  magic=$(od -An -N4 -tx1 "$1" 2>/dev/null | tr -d ' \n')
  case "$magic" in
  cffaedfe | cefaedfe | feedfacf | feedface | cafebabe | bebafeca) return 0 ;;
  *) return 1 ;;
  esac
}

# The signing identifier of a binary: `com.agentharbor.<name>`, where the name
# drops makeWrapper's leading dot and `-wrapped` suffix (`.ah-wrapped` -> ah).
# It is part of the designated requirement the Keychain's access list records,
# so it must not change between builds.
identifier_for() {
  local name="$1"
  name="${name#.}"
  name="${name%-wrapped}"
  printf '%s%s' "$IDENTIFIER_PREFIX" "$name"
}

# Refuse an identity that cannot give a teamid: partition.
check_identity() {
  if [[ -z "$identity" ]]; then
    die "no signing identity: CODESIGN_IDENTITY is not set. Run \`just user-setup\` on this Mac \
(it writes CODESIGN_IDENTITY to ~/.config/agent-harbor-dev/env), or pass --identity."
  fi
  if [[ "$identity" == "-" ]]; then
    die "refusing the ad-hoc identity '-': an ad-hoc signature gets a cdhash: Keychain partition, \
which every build changes; an Apple development or Developer ID identity is required."
  fi
  local listing line
  local security_args=(find-identity -v -p codesigning)
  if [[ -n "$keychain" ]]; then
    security_args+=("$keychain")
  fi
  listing=$("$SECURITY_BIN" "${security_args[@]}" 2>/dev/null || true)
  line=$(printf '%s\n' "$listing" | grep -F -- "$identity" | head -n 1 || true)
  if [[ -z "$line" ]]; then
    die "the signing identity $identity is not a valid code-signing identity in \
${keychain:-the keychain search list} (security find-identity -v -p codesigning)."
  fi
  if ! printf '%s\n' "$line" | grep -Eq "$TEAM_IDENTITY_KINDS"; then
    die "the signing identity $identity is not an Apple Development or Developer ID Application \
certificate ($(printf '%s' "$line" | sed 's/^[[:space:]]*//')). macOS gives code signed otherwise a \
cdhash: Keychain partition, which every build changes."
  fi
  printf 'Signing identity: %s\n' "$(printf '%s' "$line" | sed 's/^[[:space:]]*[0-9]*)[[:space:]]*//')"
}

# Check a signed binary: valid, and signed by an Apple team (the team the
# caller expects, if any). Prints the team.
verify_signed() {
  local file="$1" details team authority
  "$CODESIGN_BIN" --verify --strict "$file" || die "codesign --verify rejects $file"
  details=$("$CODESIGN_BIN" -dvv "$file" 2>&1) || die "codesign -dvv failed for $file"
  team=$(printf '%s\n' "$details" | sed -n 's/^TeamIdentifier=//p' | head -n 1)
  authority=$(printf '%s\n' "$details" | sed -n 's/^Authority=//p' | head -n 1)
  if [[ -z "$team" || "$team" == "not set" ]]; then
    die "$file has no TeamIdentifier after signing (Authority=${authority:-none}); \
its Keychain partition would be cdhash:, not teamid:."
  fi
  if [[ -n "$expected_team" && "$team" != "$expected_team" ]]; then
    die "$file is signed by team $team, not $expected_team (APPLE_DEVELOPMENT_TEAM or --team)."
  fi
  printf '%s' "$team"
}

# Replace every occurrence of $2 in the text file $1 by $3, keeping its mode.
replace_in_file() {
  local file="$1" old="$2" new="$3" content
  content=$(cat "$file")
  [[ "$content" == *"$old"* ]] || return 1
  printf '%s\n' "${content//"$old"/"$new"}" >"$file.tmp"
  chmod "$(stat -c '%a' "$file" 2>/dev/null || stat -f '%Lp' "$file")" "$file.tmp"
  mv -f "$file.tmp" "$file"
}

# Point the symlink $2 at $1 atomically: a new link renamed over the old
# one, so whatever resolves `current` meanwhile finds the old copy or the
# new one, never no link (`ln -sfn` unlinks first). The rename must not
# follow $2 into the directory it points to: GNU mv spells that -T, BSD mv
# (macOS's /bin/mv) -h.
replace_symlink() {
  local target="$1" link="$2" tmp
  tmp="$(dirname "$link")/.$(basename "$link").$$"
  ln -sfn "$target" "$tmp"
  if ! mv -T "$tmp" "$link" 2>/dev/null && ! mv -h "$tmp" "$link" 2>/dev/null; then
    rm -f "$tmp"
    die "could not point $link at $target"
  fi
}

main() {
  local source="" install_root="" dry_run="false"
  identity="${CODESIGN_IDENTITY:-}"
  keychain="${CODESIGN_KEYCHAIN:-}"
  expected_team="${APPLE_DEVELOPMENT_TEAM:-}"

  while [[ $# -gt 0 ]]; do
    case "$1" in
    --source)
      source="${2:-}"
      shift 2
      ;;
    --install-root)
      install_root="${2:-}"
      shift 2
      ;;
    --identity)
      identity="${2:-}"
      shift 2
      ;;
    --keychain)
      keychain="${2:-}"
      shift 2
      ;;
    --team)
      expected_team="${2:-}"
      shift 2
      ;;
    --dry-run)
      dry_run="true"
      shift
      ;;
    -h | --help)
      usage
      exit 0
      ;;
    *)
      usage >&2
      die "unknown argument: $1"
      ;;
    esac
  done

  [[ -n "$source" ]] || {
    usage >&2
    die "--source is required"
  }
  if [[ "${AH_MACOS_SKIP_PLATFORM_CHECK:-false}" != "true" && "$(uname -s)" != "Darwin" ]]; then
    die "this signs macOS binaries and must run on the Mac that holds the signing identity."
  fi
  if [[ -z "$install_root" ]]; then
    install_root="${XDG_DATA_HOME:-$HOME/.local/share}/agent-harbor/signed-cli"
  fi

  [[ -d "$source/bin" ]] || die "$source is not an ah package output (no bin/ directory)."
  # The store path itself: the wrapper names it, and the GC root pins it.
  # Only a top-level store path is accepted (a `result` link resolves to
  # one): the store is immutable, so what is signed is exactly the build,
  # and a directory elsewhere could change between the checks and the copy.
  local store_dir store_path name
  store_dir=$(cd -P "${NIX_STORE:-/nix/store}" 2>/dev/null && pwd -P) ||
    die "the Nix store ${NIX_STORE:-/nix/store} does not exist."
  store_path=$(cd -P "$source" && pwd -P)
  name=$(basename "$store_path")
  if [[ "$store_path" != "$store_dir/$name" || "$name" == .* ]]; then
    die "$source resolves to $store_path, which is not a Nix store path (directly under \
$store_dir); pass the ah package output or a \`result\` link to it."
  fi

  # The Mach-O that reads the Keychain is `ah` itself: bin/.ah-wrapped under
  # makeWrapper, else bin/ah.
  local reader=""
  if is_macho "$store_path/bin/.ah-wrapped"; then
    reader=".ah-wrapped"
  elif is_macho "$store_path/bin/ah"; then
    reader="ah"
  else
    die "$store_path has no Mach-O ah (bin/.ah-wrapped or bin/ah): not a macOS ah package."
  fi

  # Every Mach-O executable in bin/: `ah` reads the Keychain; the others are
  # signed too so that a team-signed daemon, which requires its peers to be of
  # its team, accepts them (specs/Sensitive-Data-Sources.md, SDS5).
  local to_sign=() entry
  for entry in "$store_path"/bin/* "$store_path"/bin/.*; do
    [[ -f "$entry" ]] || continue
    if is_macho "$entry"; then
      to_sign+=("$(basename "$entry")")
    fi
  done

  check_identity

  local dest="$install_root/$name"
  printf 'Source: %s\n' "$store_path"
  printf 'Install: %s (current -> %s)\n' "$dest" "$name"

  local keychain_args=()
  if [[ -n "$keychain" ]]; then
    keychain_args=(--keychain "$keychain")
  fi

  if [[ "$dry_run" == "true" ]]; then
    printf 'Dry run: nothing is copied, signed or installed.\n'
    for entry in "${to_sign[@]}"; do
      run "$CODESIGN_BIN" --force --sign "$identity" ${keychain_args[@]+"${keychain_args[@]}"} \
        --identifier "$(identifier_for "$entry")" --timestamp=none "$dest/bin/$entry"
    done
    if [[ "$reader" == ".ah-wrapped" ]]; then
      printf 'Rewrite %s/bin/ah to exec %s/bin/.ah-wrapped\n' "$dest" "$dest"
    fi
    run "$NIX_STORE_BIN" --add-root "$dest/.source-gcroot" --indirect --realise "$store_path"
    printf 'Point %s/current at %s (an atomic rename)\n' "$install_root" "$name"
    exit 0
  fi

  mkdir -p "$install_root"
  local stage
  stage=$(mktemp -d "$install_root/.staging.XXXXXX")
  # shellcheck disable=SC2064 # expand now: the trap must remove this stage.
  trap "rm -rf -- $(printf '%q' "$stage")" EXIT
  # Dereference: the output's symlinks point back into the store.
  cp -RL "$store_path/." "$stage/"
  chmod -R u+w "$stage"

  if [[ "$reader" == ".ah-wrapped" ]]; then
    replace_in_file "$stage/bin/ah" "$store_path/bin/.ah-wrapped" "$dest/bin/.ah-wrapped" ||
      die "$store_path/bin/ah does not exec $store_path/bin/.ah-wrapped; refusing to guess."
  fi

  local team=""
  for entry in "${to_sign[@]}"; do
    "$CODESIGN_BIN" --force --sign "$identity" ${keychain_args[@]+"${keychain_args[@]}"} \
      --identifier "$(identifier_for "$entry")" --timestamp=none "$stage/bin/$entry" ||
      die "codesign failed for bin/$entry. If the identity's keychain is locked (an SSH \
session), unlock it or run this at the Mac's screen."
    team=$(verify_signed "$stage/bin/$entry")
    printf 'Signed bin/%s as %s (TeamIdentifier=%s)\n' "$entry" "$(identifier_for "$entry")" "$team"
  done

  # Install: replace an earlier copy of the same output, then point current.
  if [[ -e "$dest" ]]; then
    local old
    old=$(mktemp -d "$install_root/.replaced.XXXXXX")
    mv "$dest" "$old/"
    rm -rf "$old"
  fi
  mv "$stage" "$dest"
  trap - EXIT
  "$NIX_STORE_BIN" --add-root "$dest/.source-gcroot" --indirect --realise "$store_path" >/dev/null ||
    die "could not register a GC root for $store_path"
  replace_symlink "$name" "$install_root/current"

  cat <<DONE
Installed: $install_root/current/bin/ah (team $team)

Use it as this Mac's ah: put $install_root/current/bin first on PATH, and point
the daemon there (nix-darwin: services.agent-harbor.launchAgentAh =
"$install_root/current/bin/ah"). The first signed build must re-create the
device CA's Keychain item once: run \`ah health fix-proxy-trust\` at the Mac's
screen and choose "Always Allow". Later builds signed by the same team read it
without a dialog.
DONE
}

main "$@"
