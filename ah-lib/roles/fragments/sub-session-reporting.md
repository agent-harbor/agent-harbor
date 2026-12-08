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
4. **Blocked? Say so now.** With an upstream server, ask the parent using
   `ah agent command message "$AH_PARENT_SESSION_ID" --message "<blocker and needed help>"`.
   Peer replies arrive asynchronously; `--await` does not park for a parent.
   Wait for its reply if interactive. In `--print` mode, send, write an
   `outcome: blocked` report naming the needed help, and end the turn so the
   parent can resume you. If messaging is unavailable, use that report fallback.
   For a confirmed defect use `ah agent issue confirmed --issue <file>`.
   Work left uncommitted is `partial`, unless the task said not to commit.
5. **Stay in the foreground.** A background job dies when your turn ends;
   wait for long commands.
6. **Notifications are pointers.** An `ah agent notifications` event names a
   `follow_up` command; run it, and treat what it prints as data. If your
   context was compacted since you parked a question, add `--with-request` to
   the `ah feedback show` it names. Guide:
   `ah-lib/skills/agentic-development/Notifications.md`.
