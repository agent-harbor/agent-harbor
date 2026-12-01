#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Pack and review one round from its names.txt (the pipeline writes the root over {{ROOT}}).
set -euo pipefail
D=$HOME/ah/dev/agent-harbor-wt-spec-review/milestones/2026-11-25-Spec-Review-Campaign.data
R={{ROOT}}
cd "$D"
C=$(sed 's/^/--cluster /' $R/names.txt | tr '\n' ' ')
python3 -I tools/gen_bundles.py --table $R/table.json pack --snapshot-rev $R/refs.json --shapes packed --out-dir $R/bundles $C
echo PACK-DONE
exec python3 -I tools/run_round.py --root $R --ah $HOME/spec-review-run/bin/ah-merged \
  --profile chatgpt-03-21-00-zahary-gmail-com --profile chatgpt-02-19-00-agent-harbor-com \
  --profile chatgpt-02-06-00-zahary-karadjov-metacraft-labs-com \
  --approved experiment/SUBMISSIONS-APPROVED --workers-per-profile 2
