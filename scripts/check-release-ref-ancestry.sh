#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Check that commits may be released: each is an ancestor of a release ref,
# and (with --require-clean) the checkout has no changes.
#
# Usage:
#   scripts/check-release-ref-ancestry.sh [--refs-file FILE] [--remote NAME]
#                                         [--require-clean] COMMIT...
#   scripts/check-release-ref-ancestry.sh [--refs-file FILE] --print-refs
#
# The release refs are listed in release-refs.toml (default: the one at the
# repository root) and are looked up as remote-tracking branches of --remote
# (default: origin), e.g. refs/remotes/origin/agents. The release workflows
# run this before any build job and set AH_BUILD_CHANNEL=release only after
# it passes (specs/Local-State-Channels.md § Build channels and § Release
# refs). It needs full history: run it in a checkout made with
# `fetch-depth: 0` (https://github.com/actions/checkout#fetch-all-history-for-all-tags-and-branches);
# a shallow repository or an unfetched release ref fails the check instead
# of passing on missing data.
#
# --print-refs prints the release refs, one per line, for other readers.
#
# The file is read with a deliberately strict parser: comments, blank lines
# and exactly one `refs = ["a", "b", ...]` array (on one line or several) of
# branch names. Anything else fails the check. The format is valid TOML
# (https://toml.io/en/v1.0.0#array), so TOML-aware readers see the same list.
#
# This guards against releasing by accident (a tag pushed on a feature
# branch), not against a malicious tagger: the file and the workflow that
# runs this script both come from the commit being released.
#
# Exit status: 0 when every commit passes, 1 when a check fails, 2 on a
# usage error.

set -euo pipefail

prog="check-release-ref-ancestry"

die() {
  printf '%s: %s\n' "$prog" "$*" >&2
  exit 1
}

usage() {
  sed -n '7,12p' "$0" | sed 's/^# \{0,1\}//' >&2
  exit 2
}

repo_root=""
refs_file=""
remote="origin"
require_clean=false
print_refs=false
commits=()

while (($#)); do
  case "$1" in
  --refs-file)
    (($# >= 2)) || usage
    refs_file="$2"
    shift 2
    ;;
  --remote)
    (($# >= 2)) || usage
    remote="$2"
    shift 2
    ;;
  --require-clean)
    require_clean=true
    shift
    ;;
  --print-refs)
    print_refs=true
    shift
    ;;
  -h | --help) usage ;;
  --)
    shift
    commits+=("$@")
    break
    ;;
  -*)
    printf '%s: unknown option: %s\n' "$prog" "$1" >&2
    usage
    ;;
  *)
    commits+=("$1")
    shift
    ;;
  esac
done

if [[ -z "$refs_file" ]]; then
  repo_root="$(git rev-parse --show-toplevel 2>/dev/null)" ||
    die "not inside a git repository; pass --refs-file"
  refs_file="${repo_root}/release-refs.toml"
fi
[[ -f "$refs_file" ]] || die "release refs file not found: ${refs_file}"

# Read the `refs` array. Comments are removed from the first `#`: a branch
# name in this file cannot contain one, so a `#` inside a value only makes
# the value invalid, which the checks below refuse.
content=""
while IFS= read -r line || [[ -n "$line" ]]; do
  line="${line%%#*}"
  content+=" ${line}"
done <"$refs_file"

array_re='^[[:space:]]*refs[[:space:]]*=[[:space:]]*\[([^][]*)\][[:space:]]*$'
[[ "$content" =~ $array_re ]] ||
  die "${refs_file}: expected exactly one \`refs = [\"branch\", ...]\` array and nothing else"
items="${BASH_REMATCH[1]}"

release_refs=()
IFS=',' read -r -a raw_items <<<"$items"
for index in "${!raw_items[@]}"; do
  item="${raw_items[$index]}"
  # Trim surrounding whitespace.
  item="${item#"${item%%[![:space:]]*}"}"
  item="${item%"${item##*[![:space:]]}"}"
  if [[ -z "$item" ]]; then
    # TOML allows one trailing comma; an empty item anywhere else is an error.
    ((index == ${#raw_items[@]} - 1)) && continue
    die "${refs_file}: empty entry in refs"
  fi
  name_re='^"([A-Za-z0-9._/-]+)"$'
  [[ "$item" =~ $name_re ]] || die "${refs_file}: not a quoted branch name: ${item}"
  name="${BASH_REMATCH[1]}"
  git check-ref-format --branch "$name" >/dev/null 2>&1 ||
    die "${refs_file}: not a valid branch name: ${name}"
  for seen in "${release_refs[@]+"${release_refs[@]}"}"; do
    [[ "$seen" != "$name" ]] || die "${refs_file}: duplicate release ref: ${name}"
  done
  release_refs+=("$name")
done
((${#release_refs[@]})) || die "${refs_file}: refs lists no release ref"

if $print_refs; then
  printf '%s\n' "${release_refs[@]}"
  exit 0
fi

((${#commits[@]})) || usage

[[ "$(git rev-parse --is-shallow-repository)" == "false" ]] ||
  die "the repository is shallow; ancestry needs full history (actions/checkout fetch-depth: 0)"

if $require_clean; then
  # Every kind of change counts: staged, unstaged, untracked and submodule
  # changes. Ignored files (build outputs) do not.
  dirty="$(git status --porcelain=v1 --untracked-files=all --ignore-submodules=none)"
  if [[ -n "$dirty" ]]; then
    printf '%s: the checkout is not clean; a release build needs a clean tree:\n%s\n' \
      "$prog" "$dirty" >&2
    exit 1
  fi
fi

tips=()
for name in "${release_refs[@]}"; do
  tip="$(git rev-parse --verify --quiet "refs/remotes/${remote}/${name}^{commit}")" ||
    die "release ref ${remote}/${name} is not fetched; fetch all branches (actions/checkout fetch-depth: 0)"
  tips+=("$tip")
done

status=0
for commit in "${commits[@]}"; do
  resolved="$(git rev-parse --verify --quiet "${commit}^{commit}")" || {
    printf '%s: not a commit: %s\n' "$prog" "$commit" >&2
    status=1
    continue
  }
  found=""
  for index in "${!release_refs[@]}"; do
    if git merge-base --is-ancestor "$resolved" "${tips[$index]}"; then
      found="${remote}/${release_refs[$index]}"
      break
    fi
  done
  if [[ -n "$found" ]]; then
    printf '%s: %s is on release ref %s\n' "$prog" "$resolved" "$found"
  else
    printf '%s: %s is on no release ref (%s); it must not be released\n' \
      "$prog" "$resolved" "${release_refs[*]}" >&2
    status=1
  fi
done
exit "$status"
