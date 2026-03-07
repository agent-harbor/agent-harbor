#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

set -euo pipefail

readonly LOG_FILE="$(mktemp "${TMPDIR:-/tmp}/test-macos-binary-utils.XXXXXX.log")"
readonly SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
TEST_ROOT=""
TEST_STATUS=1

cleanup() {
  local exit_code=$?

  if [[ -n "$TEST_ROOT" && -d "$TEST_ROOT" ]]; then
    rm -rf "$TEST_ROOT"
  fi

  if [[ $TEST_STATUS -eq 0 && $exit_code -eq 0 ]]; then
    printf 'PASS: macos binary utils\n' >&3
  else
    local log_size=0
    if [[ -f "$LOG_FILE" ]]; then
      log_size=$(wc -c <"$LOG_FILE")
    fi
    printf 'FAIL: macos binary utils (log: %s, size: %s bytes)\n' "$LOG_FILE" "$log_size" >&3
  fi
}

exec 3>&1
exec >"$LOG_FILE" 2>&1
trap cleanup EXIT

TEST_ROOT="$(mktemp -d "${TMPDIR:-/tmp}/test-macos-binary-utils.dir.XXXXXX")"
mkdir -p "$TEST_ROOT/bin"

cat >"$TEST_ROOT/bin/file" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail

if [[ "${1:-}" == "-b" ]]; then
  shift
fi

case "${1:-}" in
  *native-arm64)
    printf 'Mach-O 64-bit executable arm64\n'
    ;;
  *universal-tool)
    printf 'Mach-O universal binary with 2 architectures: [x86_64:Mach-O 64-bit executable x86_64] [arm64]\n'
    ;;
  *wrapper-script)
    printf 'POSIX shell script text executable\n'
    ;;
  *)
    printf 'data\n'
    ;;
esac
EOF
chmod +x "$TEST_ROOT/bin/file"

touch "$TEST_ROOT/native-arm64" "$TEST_ROOT/universal-tool" "$TEST_ROOT/wrapper-script" "$TEST_ROOT/plain-file"
chmod +x "$TEST_ROOT/native-arm64" "$TEST_ROOT/universal-tool" "$TEST_ROOT/wrapper-script"

export PATH="$TEST_ROOT/bin:$PATH"
source "$SCRIPT_DIR/lib/macos-binary-utils.sh"

if ! is_macho_file "$TEST_ROOT/native-arm64"; then
  echo "Expected native-arm64 to be classified as Mach-O"
  exit 1
fi

if ! is_macho_file "$TEST_ROOT/universal-tool"; then
  echo "Expected universal-tool to be classified as Mach-O"
  exit 1
fi

if is_macho_file "$TEST_ROOT/wrapper-script"; then
  echo "Expected wrapper-script to be rejected as non-Mach-O"
  exit 1
fi

if is_macho_file "$TEST_ROOT/missing"; then
  echo "Expected missing file to be rejected"
  exit 1
fi

if ! should_verify_cli_code_object "$TEST_ROOT/native-arm64"; then
  echo "Expected executable Mach-O file to require signature verification"
  exit 1
fi

if ! should_verify_cli_code_object "$TEST_ROOT/universal-tool"; then
  echo "Expected executable universal Mach-O file to require signature verification"
  exit 1
fi

if should_verify_cli_code_object "$TEST_ROOT/wrapper-script"; then
  echo "Expected wrapper-script to be skipped for CLI signature verification"
  exit 1
fi

if should_verify_cli_code_object "$TEST_ROOT/plain-file"; then
  echo "Expected non-executable plain-file to be skipped for CLI signature verification"
  exit 1
fi

cat >"$TEST_ROOT/bin/list-dylibs" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail

case "${1:-}" in
  *native-arm64)
    printf '/nix/store/test-libiconv/lib/libiconv.2.dylib\n'
    printf '/usr/lib/libSystem.B.dylib\n'
    ;;
  *universal-tool)
    printf '/usr/lib/libSystem.B.dylib\n'
    ;;
  *)
    printf '/usr/lib/libSystem.B.dylib\n'
    ;;
esac
EOF
chmod +x "$TEST_ROOT/bin/list-dylibs"

export AH_MACOS_DYLIB_LISTER="$TEST_ROOT/bin/list-dylibs"

NATIVE_DYLIBS="$(list_macho_dylibs "$TEST_ROOT/native-arm64")"
if [[ "$NATIVE_DYLIBS" != $'/nix/store/test-libiconv/lib/libiconv.2.dylib\n/usr/lib/libSystem.B.dylib' ]]; then
  echo "Unexpected dylib list for native-arm64: $NATIVE_DYLIBS"
  exit 1
fi

NIX_DYLIBS="$(list_nix_store_dylibs "$TEST_ROOT/native-arm64")"
if [[ "$NIX_DYLIBS" != '/nix/store/test-libiconv/lib/libiconv.2.dylib' ]]; then
  echo "Expected native-arm64 to report the mocked Nix dylib"
  exit 1
fi

if [[ -n "$(list_nix_store_dylibs "$TEST_ROOT/universal-tool")" ]]; then
  echo "Expected universal-tool to have no Nix dylibs"
  exit 1
fi

TEST_STATUS=0
