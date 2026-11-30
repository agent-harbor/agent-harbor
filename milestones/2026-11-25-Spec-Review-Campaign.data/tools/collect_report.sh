#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Collect one finished confirmation session: copy its report, friction notes and the checker
# files from the host, record how long it took, then landcheck and close its window.
#
#   collect_report.sh <run-root> <host> <slug>
#
# Duration is the host directory's creation time (the launcher creates it when it stages the
# batch) to the report's modification time, appended to <run-root>/confirm-durations.tsv as
# `slug<TAB>host<TAB>launch<TAB>done<TAB>minutes`. It stops at the first failure and never
# closes a window whose report is missing.
set -euo pipefail
root=${1:?run root}
host=${2:?host}
slug=${3:?slug}
d="spec-review-filing/$slug"
out="$root/reports/hostfiles/$slug"
mkdir -p "$out"
ssh -o BatchMode=yes "$host" "test -f ~/$d/report.md" || {
  echo "no report yet for $slug on $host" >&2
  exit 2
}
read -r born done_at < <(ssh -o BatchMode=yes "$host" "echo \$(stat -c %W ~/$d) \$(stat -c %Y ~/$d/report.md)")
for f in report.md checks.json ledger-waiting.json candidates.json resolutions.json new-questions.md applied.tsv; do
  scp -q "$host:$d/$f" "$out/" 2>/dev/null || true
done
scp -q "$host:$d/friction-notes-$slug.md" "$root/reports/friction-$slug.md" 2>/dev/null || true
# Open operator questions go to the broker's inbox (experiment/filing-briefs/question-broker.md).
here=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd) # the campaign data directory
mkdir -p "$here/questions/inbox"
scp -q "$host:$d/questions-$slug.md" "$here/questions/inbox/$slug.md" 2>/dev/null || true
scp -q "$host:$d/new-questions.md" "$here/questions/inbox/$slug-new.md" 2>/dev/null || true
cp "$out/report.md" "$root/reports/$slug.md"
printf '%s\t%s\t%s\t%s\t%s\n' "$slug" "$host" "$(python3 -c 'import sys,time; print(time.strftime("%Y-%m-%dT%H:%M:%S", time.localtime(int(sys.argv[1]))))' "$born")" \
  "$(python3 -c 'import sys,time; print(time.strftime("%Y-%m-%dT%H:%M:%S", time.localtime(int(sys.argv[1]))))' "$done_at")" "$(((done_at - born) / 60))" >>"$root/confirm-durations.tsv"
fleet-campaign landcheck "$host" "~/$d"
fleet-campaign close "$host" "confirm-$slug@spec-review"
echo "collected $slug: $(((done_at - born) / 60)) minutes"
# The session is closed and its results are copied: remove its work directory (the clones are 1-4 GB each) and
# its Claude scratchpad, unless a clone holds work that exists nowhere else (clean_session_dirs.sh keeps those
# and says why; the landcheck above names them too).
ssh -o BatchMode=yes "$host" "bash -s -- --apply $slug" <"$here/tools/clean_session_dirs.sh" || true
