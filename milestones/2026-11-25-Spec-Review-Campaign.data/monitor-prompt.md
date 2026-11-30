# Monitor job prompt

Recreate with CronCreate (`cron: 7,27,47 * * * *`, recurring) using this prompt.
Last created 2026-11-25 as job 217cd4ab.

SPEC-REVIEW CAMPAIGN MONITOR (manager window `spec-review`). Read-only check;
launch no new work. The plan is
`milestones/2026-11-25-Spec-Review-Campaign.milestones.org` in the worktree
`~/ah/dev/agent-harbor-wt-spec-review` (branch `campaign/spec-review-fleet`),
resume protocol in the sibling `.data/README.md`.

1. Progress: `git log --oneline -5` and `git status --short` in the worktree.
   Uncommitted campaign work older than 30 minutes is at risk: commit it
   path-limited (see the friction log for how the hooks run; never `--no-verify`
   except for a docs-only commit whose hook truly cannot run, and say so).
2. Sessions the manager spawned: sub-agents, and fleet windows tagged
   `@manager spec-review` (`fleet-campaign status`). Judge liveness by process,
   never by file mtimes. Answer a waiting session only if the plan or specs
   settle it; otherwise note it for the operator.
   2b. Fix session on nixos-ci-bare-002 (moved from arch after two OOM kills): window `fix-ah-bundle@spec-review` (`ssh nixos-ci-bare-002 tmux list-windows -t ai` or `fleet-campaign status`), workspace `~/ah/spec-review-fixes`. Check it with `fleet-campaign` (liveness by process); expected final lines `ISSUE <file> FIXED` for the two `ah bundle` issues. Confirm the issue records reach `origin/agents`. For every fix/feature window also read the pane for `Resume this session with` or a bare shell prompt: that means the agent was killed (exit 143 happened once); resume it with `ai claude --resume <id>` typed into the window, then `fleet-campaign send` a note. When a window has died (exit 143 or a bare shell), check the host for the kernel OOM killer first: `ssh <host> 'journalctl --since -2h | grep -i oom'` and `free -g`; a memory-short host needs the session moved, not resumed again. Also flag a pane that ends with `Interrupted · What should Claude do instead?` and an empty prompt: the session is parked, usually on a command the harness moved to the background (exit 130, `[AH-ANTI-HALT]`), not dead; send a note telling it to list and wait for the background command (`ah agent list-background`, `ah agent pty-snapshot`, short foreground `tail --pid` loops). Window `attach-feature@spec-review` (workspace `~/ah/spec-review-attach`): expects one final line per job (jobs A and B of its brief).
3. Host health: `df -h /nix` against the 42 GiB floor, and any `nix develop` or
   `ah` process the manager started, by PID.
4. Online reviews (from M4 on): a review with no saved raw answer, or an answer
   under 400 characters. **Modality rule (operator, 2026-11-25): only
   `--deep-think`/`--pro` reviews are allowed.** Flag any `ah ask` process or
   log line from this campaign without `--deep-think`/`--pro`, or using
   `--instant` or `--deep-research`: stop it by PID and discard its answer.

Report to the operator only when something needs them; otherwise one line:
`monitor: no change` plus the current milestone. Append anything notable to the
friction log and commit it.
