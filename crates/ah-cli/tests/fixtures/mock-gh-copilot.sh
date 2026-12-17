#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# A mock `gh` for crates/ah-cli/tests/cloud_copilot.rs: the GitHub Copilot
# cloud agent of one repository, backed by a real bare git repository.
#
#   MOCK_GH_STATE   directory for its state and its call log
#   MOCK_GH_BARE    the bare repository standing in for the GitHub one
#   MOCK_GH_WORK    a work clone of it (the mock's own; it commits there)
#   MOCK_GH_REPO    the repository's owner/name
#
# Knobs (files in MOCK_GH_STATE): `policy-off` makes `agent-task create`
# answer HTTP 403, as copilot-swe-agent does with the coding-agent policy
# off.
#
# `agent-task create` plays the agent: it refuses to start unless the
# committed copilot-setup-steps.yml reads the Agents secret it names and that
# secret was written (the setup steps would otherwise fail to restore the
# bundle), then pushes a branch with one commit and opens "pull request 1".
# `agent-task view` answers queued, in_progress, then completed.
set -u
S="$MOCK_GH_STATE"
mkdir -p "$S/files"
printf '%s\n' "$*" >>"$S/calls"
input="$(cat)"

fail() {
  echo "$1" >&2
  exit 1
}

git_work() {
  git -C "$MOCK_GH_WORK" -c user.name=copilot-swe-agent -c user.email=copilot@example.invalid "$@"
}

SESSION=6f9d2a10-3c4b-4d5e-8f70-a1b2c3d4e5f6
WORKFLOW=.github/workflows/copilot-setup-steps.yml

case "$1 ${2:-}" in
"secret set")
  [ "$4 $5" = "--app agents" ] || fail "expected --app agents"
  [ "$7" = "$MOCK_GH_REPO" ] || fail "HTTP 404: Not Found"
  printf '%s' "$input" >"$S/secret-$3"
  echo "✓ Set Agents secret $3 for $7"
  ;;
"variable set")
  printf '%s' "$7" >"$S/var-$3"
  ;;
"variable delete")
  [ -e "$S/var-$3" ] || fail "HTTP 404: Not Found"
  rm -f "$S/var-$3"
  ;;
"api repos/"*)
  path="${2#repos/"$MOCK_GH_REPO"/contents/}"
  git_work fetch -q origin
  if content=$(git_work show "origin/agents:$path" 2>/dev/null); then
    sha=$(git_work rev-parse "origin/agents:$path")
    printf '{"sha":"%s","encoding":"base64","content":"%s"}\n' "$sha" \
      "$(git_work show "origin/agents:$path" | base64 -w 60 | sed ':a;N;$!ba;s/\n/\\n/g')"
  else
    fail "gh: Not Found (HTTP 404)"
  fi
  ;;
"api --method")
  path="${4#repos/"$MOCK_GH_REPO"/contents/}"
  b64=$(printf '%s' "$input" | sed -n 's/.*"content":"\([^"]*\)".*/\1/p')
  message=$(printf '%s' "$input" | sed -n 's/.*"message":"\([^"]*\)".*/\1/p')
  git_work fetch -q origin
  git_work checkout -q -B agents origin/agents
  mkdir -p "$MOCK_GH_WORK/$(dirname "$path")"
  printf '%s' "$b64" | base64 -d >"$MOCK_GH_WORK/$path"
  git_work add "$path"
  git_work commit -q -m "$message"
  git_work push -q origin agents
  echo '{}'
  ;;
"agent-task create")
  [ -e "$S/policy-off" ] && fail "failed to create agent task: HTTP 403: Forbidden (https://api.githubcopilot.com/agents/swe/v1/jobs/$MOCK_GH_REPO)"
  git_work fetch -q origin
  setup=$(git_work show "origin/agents:$WORKFLOW" 2>/dev/null) ||
    fail "the agent started without copilot-setup-steps.yml"
  secret=$(printf '%s\n' "$setup" | sed -n 's/.*\${{ secrets\.\([A-Z_]*\) }}.*/\1/p' | head -1)
  [ -n "$secret" ] && [ -s "$S/secret-$secret" ] ||
    fail "setup steps failed: the Agents secret ${secret:-?} is not set; the bundle was not restored"
  printf '%s' "$input" >"$S/prompt"
  git_work checkout -q -B copilot/fix-the-build origin/agents
  printf 'done by the agent: %s\n' "$input" >"$MOCK_GH_WORK/AGENT.md"
  git_work add AGENT.md
  git_work commit -q -m "Fix the build"
  git_work push -q origin copilot/fix-the-build
  echo 0 >"$S/views"
  echo "https://github.com/$MOCK_GH_REPO/pull/1/agent-sessions/$SESSION"
  ;;
"agent-task view")
  [ "$3" = "$SESSION" ] || fail "HTTP 404: Not Found"
  n=$(cat "$S/views")
  echo $((n + 1)) >"$S/views"
  case "$n" in
  0) state=queued ;;
  1) state=in_progress ;;
  *) state=completed ;;
  esac
  printf '{"id":"%s","name":"Fix the build","state":"%s","repository":"%s","pullRequestNumber":1,"pullRequestUrl":"https://github.com/%s/pull/1","pullRequestState":"OPEN","createdAt":"2026-12-17T10:00:00Z","updatedAt":"2026-12-17T10:0%s:00Z"}\n' \
    "$SESSION" "$state" "$MOCK_GH_REPO" "$MOCK_GH_REPO" "$((n < 2 ? n : 2))"
  ;;
"pr view")
  printf '{"number":1,"url":"%s","state":"OPEN","isDraft":true,"headRefName":"copilot/fix-the-build","headRepository":{"id":"R_1","name":"%s"},"headRepositoryOwner":{"id":"O_1","login":"%s"}}\n' \
    "$3" "${MOCK_GH_REPO#*/}" "${MOCK_GH_REPO%%/*}"
  ;;
"repo view")
  printf '{"url":"%s"}\n' "$MOCK_GH_BARE"
  ;;
*)
  fail "mock gh: no answer for: $*"
  ;;
esac
