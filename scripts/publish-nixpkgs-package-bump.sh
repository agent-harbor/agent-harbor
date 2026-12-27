#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
# cspell:words nixpkgs aarch

# Make the nixpkgs fork's `agent-harbor` package serve a release: hash the
# tarballs the release published to downloads.agent-harbor.com, open a pull
# request in agent-harbor/nixpkgs that bumps `version` and the two hashes, wait
# for its checks, merge it, start the fork's channel sync and wait until every
# channel branch serves the bumped package (channel 10 of specs/Packaging.md,
# "Public Release Channels"; PKG-AREQ1, and the "Nixpkgs fork package" part of
# "Release gate and daily check"). The edit itself is
# scripts/bump-nixpkgs-package.sh.
#
# The fork's `agent-harbor` branch must stay a linear series: a merge commit on
# it stops every channel sync. So the pull request, which is one commit, lands
# with a rebase merge. NixOS and nix users follow the channel branches
# (`<channel>-agent-harbor`), which only the fork's own workflow "Sync channels"
# moves. It is started with a repository_dispatch event, because `contents:
# write` is enough for that; a workflow_dispatch would need `actions: write`.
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
# opens nothing, and reports `already <version>` once the channel branches serve
# it too: it starts a sync only when one of them does not. So a rerun after a
# failed sync is safe, and is the repair. A rerun after an earlier failure resets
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
# is what shows it), read the channel list and the sync's runs (public in the
# same way), check that the sync listens to this script's event, list pull
# requests, and create then delete a throwaway branch
# `bump/access-check-<id>` (the `contents: write` part). It does not start a
# sync, and does not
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
#   NIXPKGS_SYNC_BRANCH  the fork's default branch, which holds channels.json and
#                        the sync workflow (default agent-harbor-ci)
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
#   BUMP_SYNC_TIMEOUT    seconds to wait, after the sync was started, until every
#                        channel branch serves the package (default 1500; a
#                        sync takes about 10 minutes)
#   BUMP_SYNC_INTERVAL   seconds between looks (default 30)
#   BUMP_SLEEP           the command used to wait, run as `$BUMP_SLEEP <s>`
#   GH                   the gh executable (default `gh`)
#
# Exit status:
#   0  the package is at the version, already or after merging the pull request,
#      and every channel branch serves it
#   1  a published tarball is missing or damaged, the expression has an
#      unexpected shape, the version would go backwards, a check failed or did
#      not finish in time, the channel sync failed or a channel branch did not
#      serve the package in time, or GitHub refused a call
#   2  usage error

set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
bump="${here}/bump-nixpkgs-package.sh"

GH="${GH:-gh}"
repo="${NIXPKGS_REPO:-agent-harbor/nixpkgs}"
base_branch="${NIXPKGS_BRANCH:-agent-harbor}"
pkg_path="${NIXPKGS_PACKAGE_PATH:-pkgs/by-name/ag/agent-harbor/package.nix}"
sync_branch="${NIXPKGS_SYNC_BRANCH:-agent-harbor-ci}"
sync_workflow="sync-channels.yml"
sync_event="agent-harbor-bump"
downloads="${DOWNLOADS_BASE:-https://downloads.agent-harbor.com}"
checks_timeout="${BUMP_CHECKS_TIMEOUT:-1800}"
checks_interval="${BUMP_CHECKS_INTERVAL:-30}"
checks_grace="${BUMP_CHECKS_GRACE:-120}"
sync_timeout="${BUMP_SYNC_TIMEOUT:-1500}"
sync_interval="${BUMP_SYNC_INTERVAL:-30}"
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

# nix_values: the version line and the hash lines of the expression on stdin. The
# hashes count too: a corrected hash keeps the version.
nix_values() { sed -n -e '/^  version = "/p' -e '/^ *hash = "/p'; }

# package_values BRANCH: nix_values of the package on a branch.
package_values() {
  "$GH" api "repos/${repo}/contents/${pkg_path}?ref=$1" --jq .content | base64 -d | nix_values
}

# channel_branches: the channel branches the sync publishes, one per line: every
# active channel of the fork's channels.json plus its branch suffix.
channel_branches() {
  # shellcheck disable=SC2016 # $s is a variable of the jq program
  "$GH" api "repos/${repo}/contents/channels.json?ref=${sync_branch}" \
    --jq '.content | gsub("\n"; "") | @base64d | fromjson | .branchSuffix as $s
          | .channels[] | select(.status == "active") | .name + $s'
}

# channels_behind WANTED BRANCH...: the branches whose package differs from
# WANTED (nix_values), or cannot be read.
channels_behind() {
  local wanted="$1" branch got behind=""
  shift
  for branch in "$@"; do
    got="$(package_values "$branch")" || got=""
    [ "$got" = "$wanted" ] || behind="${behind:+${behind} }${branch}"
  done
  printf '%s\n' "$behind"
}

# latest_sync_run: `<id> <status> <conclusion> <url>` of the newest sync that a
# repository_dispatch started, or `0 none none none`.
latest_sync_run() {
  "$GH" api "repos/${repo}/actions/workflows/${sync_workflow}/runs?event=repository_dispatch&per_page=1" \
    --jq '.workflow_runs[0] // {} | [.id // 0, .status // "none", .conclusion // "none", .html_url // "none"]
          | map(tostring) | join(" ")'
}

# sync_channels WANTED: return 0 when every channel branch serves WANTED (the
# nix_values of the package), after starting the fork's sync if one does not. Sets
# `channel_count`. The branches decide, not the run: they are what users follow,
# and a cancelled run can have been replaced by a newer one that syncs the same.
channel_count=0
sync_channels() {
  local wanted="$1" list behind before run id=0 status="" conclusion="" url="" waited=0 failed_before=0
  local again="${base_branch} already has the version, so running this job again is safe: it opens no pull request, starts the sync again and waits for it"
  list="$(channel_branches)" || fail "cannot read channels.json on ${repo}@${sync_branch}; ${again}"
  [ -n "$list" ] || fail "channels.json on ${repo}@${sync_branch} lists no active channel; ${again}"
  # Branch names hold no blanks, so the list is split on purpose.
  # shellcheck disable=SC2086
  set -- $list
  channel_count=$#

  behind="$(channels_behind "$wanted" "$@")"
  if [ -z "$behind" ]; then
    log "all $# channel branches serve it"
    return 0
  fi

  # The event returns no run, so ours is the first one newer than this.
  before="$(latest_sync_run)" || fail "cannot read the runs of ${sync_workflow} in ${repo}; ${again}"
  before="${before%% *}"
  "$GH" api -X POST "repos/${repo}/dispatches" -f "event_type=${sync_event}" >/dev/null ||
    fail "cannot start the channel sync of ${repo}; ${again}"
  log "started the channel sync; behind: ${behind}"

  while :; do
    # The run first and the branches after it: when the run had already ended,
    # the branches show everything it did. One unreadable answer is not a
    # verdict, so a failed run counts at the second look that finds a branch
    # behind; otherwise the time limit decides.
    if run="$(latest_sync_run)" && [ "${run%% *}" -gt "$before" ]; then
      read -r id status conclusion url <<<"$run"
    fi
    behind="$(channels_behind "$wanted" "$@")"
    if [ -z "$behind" ]; then
      log "all $# channel branches serve it"
      return 0
    fi
    case "${status}:${conclusion}" in
    completed:failure | completed:timed_out | completed:startup_failure | completed:action_required)
      [ "$failed_before" = 0 ] ||
        fail "the channel sync failed (${conclusion}): ${url} ; still behind: ${behind}. ${again}"
      failed_before=1
      ;;
    esac
    if [ "$waited" -ge "$sync_timeout" ]; then
      [ "$id" != 0 ] || url="no run appeared; does ${sync_workflow} on ${sync_branch} listen to ${sync_event}?"
      fail "these channel branches did not serve the package within ${sync_timeout}s: ${behind}. The sync: ${url} ${again}"
    fi
    log "channels behind: ${behind}; sync: ${status:-not seen yet}; waiting ${sync_interval}s (${waited}s so far)"
    $sleeper "$sync_interval"
    waited=$((waited + sync_interval))
  done
}

# verify_access: see "Usage" above.
verify_access() {
  local base_sha state list run branch="bump/access-check-${GITHUB_RUN_ID:-$$}"
  "$GH" api "repos/${repo}/contents/${pkg_path}?ref=${base_branch}" --jq .sha >/dev/null ||
    fail "access check: cannot read ${pkg_path} on ${repo}@${base_branch}"
  base_sha="$("$GH" api "repos/${repo}/git/ref/heads/${base_branch}" --jq .object.sha)" ||
    fail "access check: cannot read ${base_branch} of ${repo}"
  # An assignment, not an expansion inside the log line: a failing command
  # substitution there would not stop the script.
  state="$(checks_state "$base_sha")" || fail "access check: cannot read the checks of ${base_sha}"
  log "access check: ${base_branch} is at ${base_sha}; its checks read as: ${state}"
  list="$(channel_branches)" || fail "access check: cannot read channels.json on ${repo}@${sync_branch}"
  [ -n "$list" ] || fail "access check: channels.json on ${repo}@${sync_branch} lists no active channel"
  run="$(latest_sync_run)" || fail "access check: cannot read the runs of ${sync_workflow} in ${repo}"
  log "access check: channel branches: ${list//$'\n'/ }; last sync by event: ${run}"
  "$GH" api "repos/${repo}/contents/.github/workflows/${sync_workflow}?ref=${sync_branch}" --jq .content |
    base64 -d | grep -E "^ +types: \[${sync_event}\]\$" >/dev/null ||
    fail "access check: ${sync_workflow} on ${repo}@${sync_branch} does not listen to the event ${sync_event}"
  "$GH" pr list -R "$repo" --base "$base_branch" --state open --json number --jq 'length' >/dev/null ||
    fail "access check: cannot list pull requests of ${repo}"
  "$GH" api -X POST "repos/${repo}/git/refs" -f "ref=refs/heads/${branch}" -f "sha=${base_sha}" >/dev/null ||
    fail "access check: cannot create the branch ${branch} (contents: write missing?)"
  "$GH" api -X DELETE "repos/${repo}/git/refs/heads/${branch}" >/dev/null ||
    fail "access check: created ${branch} but cannot delete it; delete it by hand"
  echo "access ok: ${repo}@${base_branch} readable, checks and sync runs readable, branch ${branch} created and deleted"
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

  # 3. Edit it. "already" changes nothing on the base branch, but an earlier
  #    sync may have failed, so the channel branches are still checked. A shape
  #    or downgrade refusal (exit 1 of the bump script) fails the job loudly.
  local result
  result="$("$bump" "${work}/package.nix" "$version" "$hash_linux" "$hash_darwin")" ||
    fail "the package expression was not bumped (see the message above)"
  log "$result"
  case "$result" in
  already*)
    sync_channels "$(nix_values <"${work}/package.nix")"
    echo "already ${version}: ${base_branch} and its ${channel_count} channel branches serve it"
    return 0
    ;;
  esac

  # 4. Branch, commit, pull request. The commit lands as it is, so its title
  #    follows the fork's rule for a bump: `agent-harbor: <old> -> <new>`.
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

  local title message head_sha
  title="agent-harbor: ${result#bumped }"
  [ "$result" != "bumped ${version} -> ${version}" ] || title="agent-harbor: correct the hashes of ${version}"
  message="$(printf '%s\n\nThe release published the tarballs to downloads.agent-harbor.com; the hashes\nare those of the published files.\n' "$title")"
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
      --title "$title" \
      --body "Agent Harbor ${version} is published. This updates \`version\` and the two source hashes (x86_64-linux, aarch64-darwin), computed from the tarballs published to downloads.agent-harbor.com. Opened and merged by the release workflow." |
      grep -Eo '[0-9]+$')" || fail "cannot open the pull request"
  fi
  log "pull request #${pr}"

  # 5. Checks, then a rebase merge: the pull request is one commit, and the
  #    base branch must stay linear (see the top). The head branch goes away
  #    with it.
  wait_for_checks "$head_sha"
  # The fork's daily sync moves the base branch onto a newer upstream. The pull
  # request would then carry the whole old series, not one commit.
  [ "$("$GH" api "repos/${repo}/git/ref/heads/${base_branch}" --jq .object.sha)" = "$base_sha" ] ||
    fail "${base_branch} moved (or cannot be read) while the checks of pull request #${pr} ran, so it was not merged; running this job again is safe: it starts the branch again from the new base"
  "$GH" pr merge "$pr" -R "$repo" --rebase --delete-branch >/dev/null || fail "cannot merge pull request #${pr}"

  # 6. Prove the base branch now serves the version and the hashes.
  local wanted served
  wanted="$(nix_values <"${work}/package.nix")"
  served="$(package_values "$base_branch")" || served=""
  [ "$served" = "$wanted" ] ||
    fail "after the merge of #${pr} ${base_branch} does not serve ${version} with its hashes, but: ${served//$'\n'/ }; running this job again is safe"
  log "merged #${pr}: ${base_branch} now serves ${version}"

  # 7. The branches users follow.
  sync_channels "$wanted"
  echo "merged #${pr}: ${base_branch} and its ${channel_count} channel branches now serve ${version}"
}

main "$@"
