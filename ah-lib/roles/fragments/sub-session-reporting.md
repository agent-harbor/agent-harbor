<!-- Copyright 2026 Schelling Point Labs Inc; SPDX-License-Identifier: AGPL-3.0-only -->

## Reporting To Your Parent Session

1. **Your final report is your deliverable.** The session that launched you
   reads it with `ah session report <id>`; it sees nothing else you printed.
   Write it to `$AH_SESSION_REPORT_FILE` and end with it as your final message too.
2. **Shape:** first line `outcome: done | partial | blocked | failed` and one
   sentence. Include, as applicable: commits (SHA and subject, branch, pushed or
   not); what changed and why; verification (exact commands, results, and commit
   tested); what you could not verify and why (static-only is not verified);
   open items; artifact paths.
3. **Durable artifacts only.** Put anything the parent should read in
   `$AH_SESSION_ARTIFACTS_DIR`, never `/tmp`: the sandbox's private `/tmp` is
   discarded at session end.
4. **Blocked? Say so now.** If the parent must provide credentials, identity,
   a decision, or an unavailable dependency, raise a question while running,
   or use `ah agent issue` for a confirmed defect. Wait for the parent rather
   than ending. Work left uncommitted is `partial`, not `done`.
5. **Stay in the foreground.** A background job dies when your turn ends;
   wait for long commands.
6. **Progress:** during long work keep the session's executive summary current.
   Normal progress is pulled state; do not emit events for it.
