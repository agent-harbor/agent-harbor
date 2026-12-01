#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Send one filing batch (see make_filing_packages.py) to a fleet host and start the session that
# confirms its findings.
#
#   launch_filing.sh <run-root> <project-dir> <batch> <host> <slug> [<cap>]
#
#   <run-root>     the round's directory (holds filing/<project-dir>/<batch>)
#   <project-dir>  the directory name under filing/ (a slash in the project becomes `__`)
#   <batch>        e.g. batch-001
#   <host>         a fleet host name (`fleet-campaign hosts`)
#   <slug>         short name: the window becomes confirm-<slug>@spec-review
#   <cap>          unconfirmed-issue bound per project (default 10, the guide's default); the number of
#                  findings checked is the batch's file_first size (make_filing_packages.py --cap)
#
# What it does, in order, stopping at the first failure: copy the batch, the guide drafts and the
# earlier filing reports to ~/spec-review-filing/<slug> on the host; fill the brief template
# (experiment/filing-briefs/confirm-batch.md); `fleet-campaign launch` the session with it.
# BRIEF=<file> in the environment launches another kind of session (reconcile.md, apply-decisions.md) from
# the same kind of batch directory: `candidates.json` with `clusters` and `file_first`.
# It never runs `ah ask` and never touches a spec.
set -euo pipefail

root=${1:?run root}
proj=${2:?project dir}
batch=${3:?batch}
host=${4:?host}
slug=${5:?slug}
cap=${6:-10}
here=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd) # the campaign data directory
src="$root/filing/$proj/$batch"
[ -f "$src/candidates.json" ] || {
  echo "no batch at $src" >&2
  exit 2
}
lib=${AH_LIB:-$here/../../ah-lib} # ah-lib of the agent-harbor worktree
[ -d "$lib/guides" ] || {
  echo "ah-lib not found at $lib (set AH_LIB)" >&2
  exit 2
}
dest="spec-review-filing/$slug"
window="confirm-$slug"

n_clusters=$(python3 -c 'import json,sys; print(len(json.load(open(sys.argv[1]))["clusters"]))' "$src/candidates.json")
n_first=$(python3 -c 'import json,sys; print(len(json.load(open(sys.argv[1]))["file_first"]))' "$src/candidates.json")
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

mkdir -p "$tmp/stage/guides" "$tmp/stage/precedent"
cp -R "$src/." "$tmp/stage/"
cp "$lib/guides/Provisional-Issues.md" "$lib/guides/Recording-Issues.md" \
  "$lib/guides/Configuring-Issue-Filing.md" "$lib/guides/Spec-Driven-Development.md" "$tmp/stage/guides/"
cp "$lib/specs/Issue-Files.md" "$tmp/stage/guides/"
cp "$lib"/workflows/issue-hunting/*.md "$tmp/stage/guides/"
cp "$here"/experiment/filing-report-*.md "$tmp/stage/precedent/"

ssh -o BatchMode=yes "$host" "mkdir -p ~/$dest"
rsync -a --delete "$tmp/stage/" "$host:$dest/"

sed -e "s|{{WINDOW}}|$window@spec-review|g" -e "s|{{PROJECT}}|$proj|g" \
  -e "s|{{BATCH_DIR}}|~/$dest|g" -e "s|{{N_CLUSTERS}}|$n_clusters|g" \
  -e "s|{{CAP}}|$cap|g" -e "s|{{N_FIRST}}|$n_first|g" -e "s|{{SLUG}}|$slug|g" \
  "${BRIEF:-$here/experiment/filing-briefs/confirm-batch.md}" >"$tmp/brief.md"
if grep -q '{{' "$tmp/brief.md"; then
  echo "unfilled placeholder in the brief" >&2
  exit 2
fi

# Launch through Agent Harbor (the `ai` default), which rotates accounts. FLEET_AI_FLAGS=--no-ah
# starts the agent directly with the host's default login, which hit its usage limit on
# 2026-11-28 ("limit resets 7am"), so it is not a fallback. When the hub does not answer (it
# did not on 2026-11-28, macbook-2012:39030) the launch fails after four tries: leave the batch
# pending and launch it again later.
fleet-campaign launch "$host" "$window" "/home/zahary/$dest" claude \
  --prompt-file "$tmp/brief.md" --manager spec-review
printf '%s\t%s\t%s\t%s\t%s\n' "$(date +%Y-%m-%dT%H:%M:%S)" "$slug" "$host" "$proj/$batch" "$n_clusters" >>"$root/confirm-launches.tsv"
echo "launched $window@spec-review on $host (batch $src, $n_clusters clusters)"
