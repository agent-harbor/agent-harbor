#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Bump the semver of a single AH base image tracked in
# images/versions.json. Mirrors scripts/bump-version.sh in shape, with
# an additional <image> argument since we track one version per image.
#
# Usage:
#   bump-image-version.sh patch <image>   # 0.1.0 -> 0.1.1
#   bump-image-version.sh minor <image>   # 0.1.0 -> 0.2.0
#   bump-image-version.sh major <image>   # 0.1.0 -> 1.0.0
#   bump-image-version.sh --set <image> <version>
#   bump-image-version.sh --show <image>
#   bump-image-version.sh --list
#
# Operates on images/versions.json at the repo root. Writes back
# atomically via a temp file + mv. Run from the agent-harbor checkout
# root; pwd-anchored to be robust against direnv/Justfile cwd.

set -euo pipefail

repo_root="$(git rev-parse --show-toplevel)"
versions_file="$repo_root/images/versions.json"

if [[ ! -f "$versions_file" ]]; then
  echo "error: $versions_file not found" >&2
  exit 1
fi

# --list: show all tracked images and their versions, exit
if [[ "${1:-}" == "--list" ]]; then
  jq -r '.images | to_entries[] | "\(.key)\t\(.value)"' "$versions_file" \
    | column -t -s $'\t'
  exit 0
fi

# All other modes need an <image> argument
mode="${1:-}"
image="${2:-}"

if [[ -z "$mode" || -z "$image" ]]; then
  cat >&2 <<EOF
Usage:
  $(basename "$0") patch <image>
  $(basename "$0") minor <image>
  $(basename "$0") major <image>
  $(basename "$0") --set <image> <version>
  $(basename "$0") --show <image>
  $(basename "$0") --list
EOF
  exit 2
fi

# Validate that the image exists in versions.json
if ! jq -e --arg img "$image" '.images | has($img)' "$versions_file" >/dev/null; then
  echo "error: '$image' not in $versions_file" >&2
  echo "tracked images:" >&2
  jq -r '.images | keys[]' "$versions_file" | sed 's/^/  /' >&2
  exit 1
fi

current="$(jq -r --arg img "$image" '.images[$img]' "$versions_file")"

case "$mode" in
  --show)
    echo "$current"
    exit 0
    ;;
  --set)
    new="${3:-}"
    if [[ -z "$new" ]]; then
      echo "error: --set requires a <version> argument" >&2
      exit 2
    fi
    # Validate semver shape (very rough — full SemVer 2.0 is more permissive
    # but we only need the X.Y.Z core; pre-release / build-meta tags are
    # not supported for image tags since they'd need URL-encoding for the
    # ghcr.io tag namespace.)
    if [[ ! "$new" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
      echo "error: '$new' is not a valid X.Y.Z semver" >&2
      exit 1
    fi
    ;;
  patch|minor|major)
    IFS='.' read -r major minor patch <<<"$current"
    case "$mode" in
      patch) patch=$((patch + 1)) ;;
      minor) minor=$((minor + 1)); patch=0 ;;
      major) major=$((major + 1)); minor=0; patch=0 ;;
    esac
    new="${major}.${minor}.${patch}"
    ;;
  *)
    echo "error: unknown mode '$mode'" >&2
    exit 2
    ;;
esac

# Write back atomically
tmp="$(mktemp -t versions.json.XXXXXX)"
trap 'rm -f "$tmp"' EXIT
jq --arg img "$image" --arg v "$new" '.images[$img] = $v' "$versions_file" > "$tmp"
mv "$tmp" "$versions_file"

echo "Bumped $image: $current -> $new"
echo ""
echo "Next steps:"
echo "  1. Review:  git diff images/versions.json"
echo "  2. Commit:  git add images/versions.json && git commit -m \"chore(images): bump $image to $new\""
echo "  3. Tag:     just create-image-tag $image"
echo "  4. Push:    git push && git push --tags"
