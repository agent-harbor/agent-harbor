#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
# cspell:words nixpkgs aarch

# Make the nixpkgs fork's `agent-harbor` package serve a release: hash the
# tarballs the release published to downloads.agent-harbor.com, open a pull
# request in agent-harbor/nixpkgs that bumps `version` and the two hashes, wait
# for its checks and merge it (channel 10 of specs/Packaging.md, "Public
# Release Channels"; PKG-AREQ1, and the "Nixpkgs fork package" part of "Release
# gate and daily check"). The edit itself is scripts/bump-nixpkgs-package.sh.
#
# Hashes come from the PUBLISHED files: the script downloads both tarballs and
# hashes them. A hash read from a failed build, or from the build job's own
# artifact, could differ from what users download.
#
# No clone: the fork is a full nixpkgs checkout, and the change is one file, so
# everything goes through the GitHub contents and git-refs APIs (the pull
# request's head is a branch of the fork itself).
#
# Idempotent: when the package is already at the version (and the hashes), it
# reports `already <version>` and opens nothing. A rerun after a failure resets
# its own branch `bump/agent-harbor-<version>` and reuses an open pull request
# for it. It refuses to move the package to an older version.
#
# Usage:
#   scripts/publish-nixpkgs-package-bump.sh <version-or-tag>
#   scripts/publish-nixpkgs-package-bump.sh --verify-access
#
# `--verify-access` changes nothing that outlives the run. It proves the token
# can do what a bump needs without a release: read the package file, read the
# check runs and the commit status of the base branch's head (a token without
# the `checks` permission can read them only because the fork is public; this
# is what shows it), list pull requests, and create then delete a throwaway
# branch `bump/access-check-<id>` (the `contents: write` part). It does not
# open or merge a pull request: that needs a diff, and `pull_requests: write`
# is shown by the App installation's permissions. The first real exercise of
# the pull request is the first release after this was added.
#
# Environment:
#   GH_TOKEN             credential for `gh`: the CI Token Provider App
#                        installation token for agent-harbor/nixpkgs, with
#                        `contents: write` and `pull_requests: write`
#   NIXPKGS_REPO         owner/name of the fork (default agent-harbor/nixpkgs)
#   NIXPKGS_BRANCH       the branch the package is served from and the pull
#                        request's base (default agent-harbor)
#   NIXPKGS_PACKAGE_PATH path of the expression in the fork
#                        (default pkgs/by-name/ag/agent-harbor/package.nix)
#   DOWNLOADS_BASE       where the tarballs are published (default
#                        https://downloads.agent-harbor.com; tests point it at
#                        a directory with a file:// URL)
#   BUMP_CHECKS_TIMEOUT  seconds to wait for the pull request's checks
#                        (default 1800)
#   BUMP_CHECKS_INTERVAL seconds between looks (default 30)
#   BUMP_CHECKS_GRACE    seconds to wait for a check to APPEAR before deciding
#                        the pull request has none (default 120). The fork's
#                        base branch requires no check, but the fork's own
#                        workflows run jobs on a pull request (pull request 7,
#                        2026-11-13: `prepare` passed in 3 minutes, `PR` and
#                        `Merge Group` were skipped). They are awaited, a
#                        skipped job counts as done, and a failing one stops
#                        the merge; the grace period only covers the seconds
#                        before the first one is registered.
#   BUMP_SLEEP           the command used to wait, run as `$BUMP_SLEEP <s>`
#   GH                   the gh executable (default `gh`)
#
# Exit status:
#   0  the package is at the version: already, or after merging the pull request
#   1  a published tarball is missing or damaged, the expression has an
#      unexpected shape, the version would go backwards, a check failed or did
#      not finish in time, or GitHub refused a call
#   2  usage error

set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
bump="${here}/bump-nixpkgs-package.sh"

GH="${GH:-gh}"
repo="${NIXPKGS_REPO:-agent-harbor/nixpkgs}"
base_branch="${NIXPKGS_BRANCH:-agent-harbor}"
pkg_path="${NIXPKGS_PACKAGE_PATH:-pkgs/by-name/ag/agent-harbor/package.nix}"
downloads="${DOWNLOADS_BASE:-https://downloads.agent-harbor.com}"
checks_timeout="${BUMP_CHECKS_TIMEOUT:-1800}"
checks_interval="${BUMP_CHECKS_INTERVAL:-30}"
checks_grace="${BUMP_CHECKS_GRACE:-120}"
sleeper="${BUMP_SLEEP:-sleep}"

work=""
cleanup() { [ -z "$work" ] || rm -rf "${work:?}"; }
trap cleanup EXIT

log() { printf 'publish-nixpkgs-package-bump: %s\n' "$*" >&2; }
fail() {
  log "$*"
  echo "::error::nixpkgs package bump: $*" >&2
  exit 1
}

usage() {
  sed -n '/^# Usage:/,/^# Environment:/p' "${BASH_SOURCE[0]}" | sed -e '$d' -e 's/^# \{0,1\}//' >&2
}

# sri_of FILE: the SRI sha256 of a file, as Nix writes it.
# Only coreutils: the hex digest is turned into bytes with printf and encoded
# with base64, so no openssl, xxd or Python is needed on the runner.
sri_of() {
  local hex
  hex="$(sha256sum "$1" | cut -d' ' -f1)"
  [[ "$hex" =~ ^[0-9a-f]{64}$ ]] || fail "cannot hash $1"
  # shellcheck disable=SC2059 # the format is the \xNN escapes built from the digest
  printf 'sha256-%s\n' "$(printf "$(printf '%s' "$hex" | sed 's/../\\x&/g')" | base64 | tr -d '\n')"
}

# fetch_tarball URL DEST: download a published file and prove it is a whole
# gzip stream; a truncated download must not be hashed as if it were the file.
fetch_tarball() {
  curl --fail --silent --show-error --location --retry 3 --retry-delay 5 \
    --output "$2" "$1" || fail "cannot download $1"
  gzip -t "$2" 2>/dev/null || fail "$1 is not a complete gzip file"
}

# checks_state SHA: print `pending`, `failed`, `green` or `none` for the commit.
# Looks at check runs and at commit statuses (a pull request may carry either).
checks_state() {
  local sha="$1" runs statuses total
  runs="$("$GH" api "repos/${repo}/commits/${sha}/check-runs" \
    --jq '[.check_runs[] | (.status + ":" + (.conclusion // ""))] | join(" ")')" ||
    fail "cannot read the check runs of ${sha}"
  statuses="$("$GH" api "repos/${repo}/commits/${sha}/status" \
    --jq '[.total_count, .state] | join(" ")')" ||
    fail "cannot read the commit status of ${sha}"
  total="${statuses%% *}"
  statuses="${statuses#* }"

  if [ -z "$runs" ] && [ "$total" = 0 ]; then
    echo none
    return 0
  fi
  local r
  for r in $runs; do
    case "$r" in
    completed:success | completed:neutral | completed:skipped) ;;
    completed:*)
      echo failed
      return 0
      ;;
    *)
      echo pending
      return 0
      ;;
    esac
  done
  if [ "$total" != 0 ]; then
    case "$statuses" in
    success) ;;
    failure | error)
      echo failed
      return 0
      ;;
    *)
      echo pending
      return 0
      ;;
    esac
  fi
  echo green
}

# wait_for_checks SHA: return 0 when the checks are green, or none appeared
# within the grace period; fail on a failed check or on the timeout.
wait_for_checks() {
  local sha="$1" waited=0 state
  while :; do
    state="$(checks_state "$sha")"
    case "$state" in
    green)
      log "checks are green"
      return 0
      ;;
    failed) fail "a check of the pull request failed; it stays open for inspection" ;;
    none)
      if [ "$waited" -ge "$checks_grace" ]; then
        log "no check appeared within ${checks_grace}s; the base branch requires none, so the pull request is mergeable"
        return 0
      fi
      ;;
    esac
    if [ "$waited" -ge "$checks_timeout" ]; then
      fail "checks did not finish within ${checks_timeout}s (last state: ${state})"
    fi
    log "checks: ${state}; waiting ${checks_interval}s (${waited}s so far)"
    $sleeper "$checks_interval"
    waited=$((waited + checks_interval))
  done
}

# verify_access: see "Usage" above.
verify_access() {
  local base_sha state branch="bump/access-check-${GITHUB_RUN_ID:-$$}"
  "$GH" api "repos/${repo}/contents/${pkg_path}?ref=${base_branch}" --jq .sha >/dev/null ||
    fail "access check: cannot read ${pkg_path} on ${repo}@${base_branch}"
  base_sha="$("$GH" api "repos/${repo}/git/ref/heads/${base_branch}" --jq .object.sha)" ||
    fail "access check: cannot read ${base_branch} of ${repo}"
  # An assignment, not an expansion inside the log line: a failing command
  # substitution there would not stop the script.
  state="$(checks_state "$base_sha")" || fail "access check: cannot read the checks of ${base_sha}"
  log "access check: ${base_branch} is at ${base_sha}; its checks read as: ${state}"
  "$GH" pr list -R "$repo" --base "$base_branch" --state open --json number --jq 'length' >/dev/null ||
    fail "access check: cannot list pull requests of ${repo}"
  "$GH" api -X POST "repos/${repo}/git/refs" -f "ref=refs/heads/${branch}" -f "sha=${base_sha}" >/dev/null ||
    fail "access check: cannot create the branch ${branch} (contents: write missing?)"
  "$GH" api -X DELETE "repos/${repo}/git/refs/heads/${branch}" >/dev/null ||
    fail "access check: created ${branch} but cannot delete it; delete it by hand"
  echo "access ok: ${repo}@${base_branch} readable, checks readable, branch ${branch} created and deleted"
}

main() {
  case "${1:-}" in
  -h | --help)
    usage
    return 0
    ;;
  --verify-access)
    [ "$#" -eq 1 ] || {
      echo "publish-nixpkgs-package-bump: --verify-access takes no other argument" >&2
      return 2
    }
    verify_access
    return $?
    ;;
  esac
  [ "$#" -eq 1 ] || {
    echo "publish-nixpkgs-package-bump: expected one argument, got $#" >&2
    usage
    return 2
  }
  local version="${1#v}"
  if [[ ! "$version" =~ ^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$ ]]; then
    echo "publish-nixpkgs-package-bump: version must look like 1.2.3 or v1.2.3, got '$1'" >&2
    return 2
  fi

  work="$(mktemp -d)"

  # 1. Hash what is published.
  log "hashing the published ${version} tarballs"
  fetch_tarball "${downloads}/linux/v${version}/agent-harbor-portable-${version}-x86_64-linux.tar.gz" "${work}/linux.tar.gz"
  fetch_tarball "${downloads}/macos/v${version}/ah-macos-arm64.tar.gz" "${work}/macos.tar.gz"
  local hash_linux hash_darwin
  hash_linux="$(sri_of "${work}/linux.tar.gz")"
  hash_darwin="$(sri_of "${work}/macos.tar.gz")"
  log "x86_64-linux ${hash_linux}"
  log "aarch64-darwin ${hash_darwin}"

  # 2. The expression as the base branch has it now.
  local blob_sha
  "$GH" api "repos/${repo}/contents/${pkg_path}?ref=${base_branch}" --jq .content |
    base64 -d >"${work}/package.nix" || fail "cannot read ${pkg_path} on ${repo}@${base_branch}"
  [ -s "${work}/package.nix" ] || fail "${pkg_path} on ${repo}@${base_branch} is empty"

  # 3. Edit it. "already" is a successful no-op; a shape or downgrade refusal
  #    (exit 1 of the bump script) fails the job loudly.
  local result
  result="$("$bump" "${work}/package.nix" "$version" "$hash_linux" "$hash_darwin")" ||
    fail "the package expression was not bumped (see the message above)"
  log "$result"
  case "$result" in
  already*)
    echo "already ${version}"
    return 0
    ;;
  esac

  # 4. Branch, commit, pull request.
  local branch="bump/agent-harbor-${version}" base_sha
  base_sha="$("$GH" api "repos/${repo}/git/ref/heads/${base_branch}" --jq .object.sha)" ||
    fail "cannot read ${base_branch} of ${repo}"
  if ! "$GH" api -X POST "repos/${repo}/git/refs" -f "ref=refs/heads/${branch}" -f "sha=${base_sha}" >/dev/null 2>&1; then
    # A branch left by an earlier failed run: start it again from the base.
    "$GH" api -X PATCH "repos/${repo}/git/refs/heads/${branch}" -f "sha=${base_sha}" -F force=true >/dev/null ||
      fail "cannot create or reset the branch ${branch}"
  fi
  blob_sha="$("$GH" api "repos/${repo}/contents/${pkg_path}?ref=${branch}" --jq .sha)" ||
    fail "cannot read ${pkg_path} on ${branch}"

  local message head_sha
  message="$(printf 'chore(agent-harbor): bump the package to %s\n\nThe release published the tarballs to downloads.agent-harbor.com; the hashes\nare those of the published files.\n' "${version}")"
  head_sha="$("$GH" api -X PUT "repos/${repo}/contents/${pkg_path}" \
    -f "message=${message}" \
    -f "content=$(base64 <"${work}/package.nix" | tr -d '\n')" \
    -f "sha=${blob_sha}" -f "branch=${branch}" --jq .commit.sha)" ||
    fail "cannot commit the bumped expression to ${branch}"

  local pr
  pr="$("$GH" pr list -R "$repo" --head "$branch" --base "$base_branch" --state open --json number --jq '.[0].number // empty')" ||
    fail "cannot list pull requests"
  if [ -z "$pr" ]; then
    pr="$("$GH" pr create -R "$repo" --base "$base_branch" --head "$branch" \
      --title "chore(agent-harbor): bump the package to ${version}" \
      --body "Agent Harbor ${version} is published. This updates \`version\` and the two source hashes (x86_64-linux, aarch64-darwin), computed from the tarballs published to downloads.agent-harbor.com. Opened and merged by the release workflow." |
      grep -Eo '[0-9]+$')" || fail "cannot open the pull request"
  fi
  log "pull request #${pr}"

  # 5. Checks, then merge. A merge commit, as the landing rules say; the head
  #    branch goes away with it.
  wait_for_checks "$head_sha"
  "$GH" pr merge "$pr" -R "$repo" --merge --delete-branch >/dev/null || fail "cannot merge pull request #${pr}"

  # 6. Prove the base branch now serves the version.
  local served
  served="$("$GH" api "repos/${repo}/contents/${pkg_path}?ref=${base_branch}" --jq .content | base64 -d |
    sed -n 's/^  version = "\([^"]*\)";.*/\1/p')"
  [ "$served" = "$version" ] || fail "after the merge ${base_branch} serves '${served}', not ${version}"
  echo "merged #${pr}: ${base_branch} now serves ${version}"
}

main "$@"
