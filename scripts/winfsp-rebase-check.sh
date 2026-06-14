#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Companion to scripts/winfsp-rebaseall.bat -- checks whether the
# developer's Git-Bash msys-2.0.dll has been rebased away from the
# Cygwin factory ImageBase that collides with WinFsp's kernel-side
# per-IRP allocations.  See specs/Public/AgentFS/Cygwin-Binary-Rebasing.md.
#
# Exit codes:
#   0 -- msys-2.0.dll is rebased (or not at factory ImageBase)
#   1 -- msys-2.0.dll is at the factory ImageBase (rebase required)
#   2 -- could not locate msys-2.0.dll
#
# Reads the PE optional header's ImageBase field directly so this
# script works in any shell with /usr/bin/rebase missing (e.g. from
# a CI image that strips Cygwin tooling).

set -euo pipefail

# Cygwin's documented factory ImageBase for msys-2.0.dll.  Anything
# inside [FACTORY_LOW, FACTORY_HIGH] is treated as "not rebased".
FACTORY_LOW=0x0000000180040000      # generous lower bound
FACTORY_HIGH=0x00000002F0000000     # upper bound (rebaseall typically lands above this)

find_msys_dll() {
    local candidate
    for candidate in \
        "${GIT_BASH_INSTALL_ROOT:-}/usr/bin/msys-2.0.dll" \
        "/c/Users/${USERNAME:-${USER:-}}/scoop/apps/git/current/usr/bin/msys-2.0.dll" \
        "/usr/bin/msys-2.0.dll" \
        "/mingw64/bin/msys-2.0.dll"
    do
        [ -n "$candidate" ] && [ -f "$candidate" ] && { echo "$candidate"; return 0; }
    done
    # Fallback: walk PATH for bash.exe and derive the usr/bin sibling
    if command -v bash.exe >/dev/null 2>&1; then
        local b root
        b=$(command -v bash.exe)
        root=${b%/usr/bin/bash.exe}
        [ -f "$root/usr/bin/msys-2.0.dll" ] && { echo "$root/usr/bin/msys-2.0.dll"; return 0; }
    fi
    return 1
}

read_image_base() {
    # PE layout:
    #   offset 0x3C (4 bytes LE) -> e_lfanew (offset of PE\0\0 signature)
    #   PE signature: "PE\0\0" (4 bytes)
    #   COFF header  (20 bytes)
    #   Optional header starts at e_lfanew + 24
    #     +0  Magic (2 bytes): 0x10B = PE32, 0x20B = PE32+ (64-bit)
    #     PE32:  ImageBase at offset +28 (4 bytes)
    #     PE32+: ImageBase at offset +24 (8 bytes)
    local dll=$1
    local e_lfanew magic opt_header_off image_base
    e_lfanew=$(od -An -t u4 -N 4 -j 60 "$dll" | tr -d ' ')
    magic=$(od -An -t u2 -N 2 -j $((e_lfanew + 24)) "$dll" | tr -d ' ')
    opt_header_off=$((e_lfanew + 24))
    case "$magic" in
        267)   # PE32 (0x10B)
            image_base=$(od -An -t u4 -N 4 -j $((opt_header_off + 28)) "$dll" | tr -d ' ')
            printf '0x%016X\n' "$image_base"
            ;;
        523)   # PE32+ (0x20B) — 64-bit
            # ImageBase is 8 bytes little-endian; read as two u4s
            local low high
            low=$(od -An -t u4 -N 4 -j $((opt_header_off + 24)) "$dll" | tr -d ' ')
            high=$(od -An -t u4 -N 4 -j $((opt_header_off + 28)) "$dll" | tr -d ' ')
            image_base=$(( (high << 32) | low ))
            printf '0x%016X\n' "$image_base"
            ;;
        *)
            echo "ERROR: unknown PE optional-header magic: $magic" >&2
            return 1
            ;;
    esac
}

main() {
    local dll image_base lo hi
    if ! dll=$(find_msys_dll); then
        echo "FAIL: msys-2.0.dll not found on PATH or in known locations."
        echo "      Set GIT_BASH_INSTALL_ROOT to your Git Bash install dir and re-run."
        return 2
    fi
    echo "msys-2.0.dll: $dll"
    image_base=$(read_image_base "$dll")
    echo "ImageBase:    $image_base"

    lo=$(printf '%d' "$FACTORY_LOW")
    hi=$(printf '%d' "$FACTORY_HIGH")
    local base_dec
    base_dec=$(printf '%d' "$image_base")

    if [ "$base_dec" -ge "$lo" ] && [ "$base_dec" -le "$hi" ]; then
        echo
        echo "RESULT: NOT rebased -- ImageBase is inside the Cygwin factory range"
        echo "        ($FACTORY_LOW .. $FACTORY_HIGH)."
        echo "        Run scripts/winfsp-rebaseall.bat from a fresh cmd.exe, or"
        echo "        invoke \`just winfsp-rebaseall\`."
        return 1
    fi
    echo
    echo "RESULT: OK -- ImageBase has been moved out of the factory range."
    echo "        WinFsp + Cygwin fork should be deterministic on this host."
    return 0
}

main "$@"
