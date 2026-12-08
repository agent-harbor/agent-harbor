#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
# Drives the phases through heavy-slot with capped memory and jobs; logs timings.
set -uo pipefail
export AHE_ROOT="$HOME/ahe-linux-proof"
D="$HOME/ahe-linux-proof-ctl"
cd "$D"
FHS=$(nix build --impure --no-link --print-out-paths -f fhs.nix) || exit 1
for p in ${PHASES:-sync build zip}; do
  echo "== $p start $(date -Is) disk: $(df -h --output=avail / | tail -1)" | tee -a "$D/timeline.log"
  ~/dotfiles/bin/heavy-slot --timeout 14h --mem 28 -- systemd-run --user --scope -p MemoryMax=30G -p MemorySwapMax=0 \
    "$FHS/bin/ahe-electron-fhs" -c "/usr/bin/time -v -o $D/$p.time $D/phase.sh $p" >"$D/$p.log" 2>&1
  rc=$?
  echo "== $p end $(date -Is) rc=$rc tree: $(du -sh "$AHE_ROOT" 2>/dev/null | cut -f1)" | tee -a "$D/timeline.log"
  [ $rc -eq 0 ] || exit $rc
done
echo DONE | tee -a "$D/timeline.log"
