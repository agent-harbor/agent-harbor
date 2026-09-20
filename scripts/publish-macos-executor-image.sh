#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Publish the M0.d managed macOS executor image and record the result in
# nix/vm-recipes/macos-executor/image.json.
#
# This is the write half of M0.d's "keep the artifact versioned" item. The read
# half is build-macos-executor-image.sh --from-published, which clones
# `<repository>@<digest>` and provisions nothing.
#
# What it does, in order:
#
#   1. Refuses unless the recipe directory is clean in git. The artifact is
#      recorded with the commit that produced it; publishing something whose
#      inputs are not in any commit produces a record that names the wrong
#      thing, which is worse than no record.
#   2. Pushes through scripts/publish-base-image.sh - the same script the
#      ah-base-images workflow uses - so the token still never reaches argv or
#      the environment, and `tart logout` still fires on any exit.
#   3. Resolves the digest the tag now points at, read-only, from the registry.
#   4. Prints the artifact.published object, and with --record writes it into
#      image.json.
#
# Why a digest at all, when the tag is right there: tart's own OCI cache is
# keyed by manifest digest, with the tag stored as a symlink into the digest
# directory (`~/.tart/cache/OCIs/<host>/<repo>/<tag> -> .../sha256:<hex>`). The
# digest is what tart treats as the image's identity; the tag is a label that
# a later push can move. A run that selects by tag is selecting whatever
# answers to that name today.
#
# Auth is identical to publish-base-image.sh: a GitHub App installation access
# token via --token-file or --token-stdin.
#
# Usage:
#   scripts/publish-macos-executor-image.sh \
#       [--vm <local-name>] [--version <vX.Y.Z>] \
#       (--token-file <path> | --token-stdin) \
#       [--also-latest] [--record] [--dry-run]
#
# Example (review the plan, contact nothing):
#   scripts/publish-macos-executor-image.sh --dry-run
#
# Example (publish and record):
#   scripts/mint-app-installation-token.sh \
#     | scripts/publish-macos-executor-image.sh --token-stdin --record

set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)"
recipe_rel="nix/vm-recipes/macos-executor"
image_json="$repo_root/$recipe_rel/image.json"
publisher="$repo_root/scripts/publish-base-image.sh"

die() {
  echo "publish-macos-executor-image: $*" >&2
  exit 1
}

read_json() {
  python3 -c '
import json, sys
doc = json.load(open(sys.argv[1]))
for key in sys.argv[2].split("."):
    doc = doc[key]
print(doc)
' "$image_json" "$1"
}

vm_name=""
version=""
token=""
token_source=""
also_latest=0
record=0
dry_run=0

while [[ $# -gt 0 ]]; do
  case "$1" in
  --vm)
    vm_name="${2:?}"
    shift 2
    ;;
  --version)
    version="${2:?}"
    shift 2
    ;;
  --token-file)
    [[ -f "${2:?}" ]] || die "--token-file '$2' not readable"
    token="$(cat "$2")"
    token_source="file:$2"
    shift 2
    ;;
  --token-stdin)
    token="$(cat)"
    token_source="stdin"
    shift
    ;;
  --also-latest)
    also_latest=1
    shift
    ;;
  --record)
    record=1
    shift
    ;;
  --dry-run)
    dry_run=1
    shift
    ;;
  -h | --help)
    sed -n '5,46p' "${BASH_SOURCE[0]}"
    exit 0
    ;;
  *) die "unknown argument: $1" ;;
  esac
done

[[ -f "$image_json" ]] || die "no such image definition: $image_json"
[[ -x "$publisher" || -f "$publisher" ]] || die "missing $publisher"

repository="$(read_json artifact.repository)"
[[ -n "$vm_name" ]] || vm_name="$(read_json artifact.localName)"
[[ -n "$version" ]] || version="$(read_json artifact.version)"
base_digest="$(read_json base.digest)"
tag="$repository:$version"

# --- 1. the artifact has to be nameable -------------------------------------

command -v git >/dev/null || die "git is not on PATH; the published record needs a commit to name"
source_commit="$(git -C "$repo_root" rev-parse HEAD)"
if [[ -n "$(git -C "$repo_root" status --porcelain -- "$recipe_rel")" ]]; then
  die "$recipe_rel has uncommitted changes, so commit $source_commit does not describe what would be published.
  Commit the recipe first: the point of recording sourceCommit is that somebody can rebuild the artifact from it."
fi

echo "==> local VM:   $vm_name"
echo "==> tag:        $tag"
echo "==> base:       $base_digest"
echo "==> commit:     $source_commit"

publish_args=("$vm_name" "$tag" --token-stdin)
if ((also_latest == 1)); then
  publish_args+=(--also-tag "$repository:latest")
fi

if ((dry_run == 1)); then
  echo ""
  echo "--dry-run: nothing was pushed and no registry was contacted."
  echo "The command this would have run is:"
  printf '  <token> | bash %s' "${publisher#"$repo_root"/}"
  printf ' %q' "${publish_args[@]}"
  printf '\n'
  exit 0
fi

[[ -n "$token" ]] || die "provide a GitHub App installation token via --token-file or --token-stdin (or pass --dry-run)"

# --- 2. push through the audited path ---------------------------------------

echo ""
echo "==> pushing (token source: $token_source)"
printf '%s' "$token" | bash "$publisher" "${publish_args[@]}"

# --- 3. read back what the tag now resolves to ------------------------------
#
# Read-only, and deliberately asked of the registry rather than of the local
# machine: what a consumer will select is what ghcr.io says the tag means, not
# what this host happens to have cached.
resolve_digest() { # repository tag token -> sha256:<hex> on stdout
  local repo="$1" ref="$2" tok="$3"
  local registry="${repo%%/*}"
  local path="${repo#*/}"
  local bearer
  bearer="$(
    curl -fsSL -u "x-access-token:$tok" \
      "https://$registry/token?service=$registry&scope=repository:$path:pull" |
      python3 -c 'import json,sys; print(json.load(sys.stdin)["token"])'
  )" || return 1
  curl -fsSL -I \
    -H "Authorization: Bearer $bearer" \
    -H "Accept: application/vnd.oci.image.manifest.v1+json" \
    -H "Accept: application/vnd.oci.image.index.v1+json" \
    -H "Accept: application/vnd.docker.distribution.manifest.v2+json" \
    "https://$registry/v2/$path/manifests/$ref" |
    tr -d '\r' | awk 'tolower($1) == "docker-content-digest:" {print $2}'
}

echo ""
echo "==> resolving $tag"
digest="$(resolve_digest "$repository" "$version" "$token")" ||
  die "pushed $tag, but could not read its digest back from the registry. Re-run with --record once you have it, or record artifact.published by hand - do NOT leave a tag recorded without the digest it means."
[[ "$digest" == sha256:* && ${#digest} -eq 71 ]] ||
  die "pushed $tag, but the registry returned '$digest' instead of a sha256 digest"

published_at="$(date -u +%Y-%m-%dT%H:%M:%SZ)"

echo ""
echo "artifact.published:"
python3 -c '
import json, sys
print(json.dumps({
    "tag": sys.argv[1],
    "digest": sys.argv[2],
    "publishedAt": sys.argv[3],
    "baseDigest": sys.argv[4],
    "sourceCommit": sys.argv[5],
}, indent=2))
' "$tag" "$digest" "$published_at" "$base_digest" "$source_commit"

# --- 4. record it -----------------------------------------------------------

if ((record == 0)); then
  echo ""
  echo "Not recorded (pass --record to write this into $recipe_rel/image.json)."
  exit 0
fi

python3 -c '
import json, sys
path = sys.argv[1]
with open(path) as handle:
    doc = json.load(handle)
doc["artifact"]["published"] = {
    "tag": sys.argv[2],
    "digest": sys.argv[3],
    "publishedAt": sys.argv[4],
    "baseDigest": sys.argv[5],
    "sourceCommit": sys.argv[6],
}
with open(path, "w") as handle:
    json.dump(doc, handle, indent=2)
    handle.write("\n")
' "$image_json" "$tag" "$digest" "$published_at" "$base_digest" "$source_commit"

echo ""
echo "Recorded in $recipe_rel/image.json. Commit it, then a run can select the"
echo "image instead of rebuilding it:"
echo "  $recipe_rel/build-macos-executor-image.sh --from-published"
