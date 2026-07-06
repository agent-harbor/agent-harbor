#!/usr/bin/env bash
# Campaign monitor: snapshot state every 5 min until the outer campaign exits.
set -u
WT=/home/zahary/ah/login-campaign-wt
SRV=http://127.0.0.1:43107
CAMP_PID=423985
export PATH="$WT/target/debug:$PATH"
cd "$WT" || exit 1
LOG="$WT/monitor.log"
snap() {
  {
    echo "===== $(date '+%H:%M:%S') ====="
    echo "-- campaign proc alive: $(kill -0 $CAMP_PID 2>/dev/null && echo YES || echo NO)"
    echo "-- milestone status --"
    ./target/debug/ah milestone status specs/Public/Interactive-Login-Requests.milestones.org 2>&1 | grep -E "Overall progress|Current milestone"
    echo "-- sessions on campaign server --"
    ./target/debug/ah session list --remote-server "$SRV" 2>&1 | head -25
    echo "-- git worktree count (isolation) --"
    git worktree list 2>&1 | wc -l
    echo "-- campaign-run.log tail --"
    tail -4 campaign-run.log 2>&1
    echo
  } >> "$LOG" 2>&1
}
while kill -0 "$CAMP_PID" 2>/dev/null; do
  snap
  sleep 300
done
snap
echo "===== CAMPAIGN EXITED $(date '+%H:%M:%S') =====" >> "$LOG"
