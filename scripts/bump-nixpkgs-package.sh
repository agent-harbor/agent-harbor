#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
# cspell:words nixpkgs aarch

# Point the nixpkgs fork's `agent-harbor` package expression at a release: set
# `version` and the two per-platform source hashes (channel 10 of
# specs/Packaging.md, "Public Release Channels"; PKG-AREQ1).
#
# Only the three values change. The expression builds each source URL from
# `version`, so the URLs follow; everything else in the file is left byte for
# byte as it was.
#
# Usage:
#   scripts/bump-nixpkgs-package.sh <package.nix> <version> <hash-x86_64-linux> <hash-aarch64-darwin>
#
#   <version>  0.6.17 (a leading v is accepted and dropped)
#   <hash-*>   the SRI sha256 of the PUBLISHED tarball, `sha256-<base64>=`
#              (`nix hash file --type sha256 --sri <file>`), never a hash read
#              from a failed build
#
# Output: one line on stdout, `bumped <old> -> <new>` or `already <new>`.
# The file is written only when something changes, so a second run with the
# same arguments is a no-op.
#
# Exit status:
#   0  bumped, or already current
#   1  the file does not have the expected shape (so a refactor of the
#      expression fails the release job loudly, instead of an edit that
#      silently misses), or the new version is OLDER than the current one (a
#      republish of an old tag must not move the package backwards)
#   2  usage error: a missing argument, a bad version, a malformed hash, an
#      unreadable file
#
# The expected shape (checked before anything is written):
#   - exactly one line `  version = "<x.y.z>";` (two-space indent: the one in
#     the top-level `let`, not a nested attribute);
#   - exactly one `x86_64-linux = {` block and one `aarch64-darwin = {` block
#     inside `sources`, each holding exactly one `hash = "sha256-...";` line.
#     A trailing `# comment` after the `;` is kept.

set -euo pipefail

usage() {
  sed -n '/^# Usage:/,/^# Output:/p' "${BASH_SOURCE[0]}" | sed -e '$d' -e 's/^# \{0,1\}//' >&2
}

die_usage() {
  echo "bump-nixpkgs-package: $1" >&2
  usage
  exit 2
}

die_shape() {
  echo "bump-nixpkgs-package: unexpected package.nix shape: $1" >&2
  echo "  The script edits one \`version = \"x.y.z\";\` line and one \`hash = \"sha256-...\";\` line in each" >&2
  echo "  of the x86_64-linux and aarch64-darwin blocks of \`sources\`; teach it the new shape." >&2
  exit 1
}

# sri_ok VALUE: an SRI sha256 is "sha256-" and 44 base64 characters (32 bytes).
sri_ok() {
  [[ "$1" =~ ^sha256-[A-Za-z0-9+/]{43}=$ ]]
}

# Global, not local to main: the EXIT trap runs after main has returned.
tmp=""

main() {
  case "${1:-}" in
  -h | --help)
    usage
    return 0
    ;;
  esac
  [ "$#" -eq 4 ] || die_usage "expected 4 arguments, got $#"

  local file="$1" version="${2#v}" hash_linux="$3" hash_darwin="$4"

  if [ ! -f "$file" ] || [ ! -r "$file" ]; then die_usage "cannot read '$file'"; fi
  [[ "$version" =~ ^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$ ]] ||
    die_usage "version must look like 1.2.3, got '$2'"
  sri_ok "$hash_linux" || die_usage "the x86_64-linux hash is not an SRI sha256 (sha256-<44 base64 chars>): '$hash_linux'"
  sri_ok "$hash_darwin" || die_usage "the aarch64-darwin hash is not an SRI sha256 (sha256-<44 base64 chars>): '$hash_darwin'"

  # --- check the shape before touching anything ------------------------------
  local n
  n="$(grep -cE '^  version = "[^"]*";' "$file" || true)"
  [ "$n" = 1 ] || die_shape "expected exactly one '  version = \"...\";' line, found $n"

  local platform
  for platform in x86_64-linux aarch64-darwin; do
    n="$(grep -cE "^    ${platform} = \{\$" "$file" || true)"
    [ "$n" = 1 ] || die_shape "expected exactly one '    ${platform} = {' block, found $n"
    # The block runs from its opening line to the first line that is just `    };`.
    n="$(awk -v p="$platform" '
      $0 == "    " p " = {" { inblk = 1; next }
      inblk && $0 == "    };" { inblk = 0 }
      inblk && /^      hash = "sha256-[^"]*";/ { c++ }
      END { print c + 0 }
    ' "$file")"
    [ "$n" = 1 ] || die_shape "expected exactly one 'hash = \"sha256-...\";' line in the ${platform} block, found $n"
  done

  local old
  old="$(sed -n 's/^  version = "\([^"]*\)";.*/\1/p' "$file")"

  # Never move backwards: sort -V puts the older version first.
  if [ "$old" != "$version" ] && [ "$(printf '%s\n%s\n' "$old" "$version" | sort -V | head -n 1)" = "$version" ]; then
    echo "bump-nixpkgs-package: refusing to downgrade ${old} -> ${version} (a republish of an old release must not move the package back)" >&2
    exit 1
  fi

  # --- edit into a temporary file, compare, then write through ----------------
  tmp="$(mktemp)"
  trap 'rm -f "${tmp:-}"' EXIT
  awk -v ver="$version" -v hl="$hash_linux" -v hd="$hash_darwin" '
    /^  version = "[^"]*";/ {
      sub(/"[^"]*"/, "\"" ver "\"")
    }
    $0 == "    x86_64-linux = {" { cur = hl }
    $0 == "    aarch64-darwin = {" { cur = hd }
    cur != "" && /^      hash = "sha256-[^"]*";/ {
      sub(/"sha256-[^"]*"/, "\"" cur "\"")
      cur = ""
    }
    { print }
  ' "$file" >"$tmp"

  # Compared in the shell, not with `cmp`: the self-hosted runner has no
  # diffutils, and a missing `cmp` made this test fail, so a current package was
  # reported as "bumped" and an empty pull request was opened and merged
  # (2026-11-13, dispatch of nixpkgs-package-bump.yml). The trailing `x` keeps
  # the final newline, which command substitution would otherwise strip.
  if [ "$(
    cat "$file"
    printf x
  )" = "$(
    cat "$tmp"
    printf x
  )" ]; then
    echo "already ${version}"
    return 0
  fi
  # Write through the existing file, which keeps its mode and ownership
  # (`mktemp` makes a 0600 file, and `chmod --reference` is not portable).
  cat "$tmp" >"$file"
  echo "bumped ${old} -> ${version}"
}

main "$@"
