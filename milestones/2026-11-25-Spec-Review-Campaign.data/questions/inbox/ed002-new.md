# New questions (confirm-ed002)

## NQ-1 (agent-harbor, from Q-805): Does `safety-prompts` on its own let the Manager `continue` a session?

The drafted wording says every other category implies `continue`, but the committed mapping gives `safety-prompts` no `ConsentBoundary` flag, and `safety-prompts` is on by default, so implying `continue` would let a Manager steer sessions whose `--auto-answer` is otherwise `none`. The specs now say the four Manager categories (and so `all`) imply `continue`, and keep `safety-prompts` mapping to no flag.

- Options: (1) No, as now written: `safety-prompts` only permits accepting a third-party agent's destructive-command prompt. (2) Yes: `safety-prompts` implies `continue` too (AQA § Category values and § Mapping change; a default session then consents to `continue`).
- Evidence: `specs/Agent-Question-Automation.md` § Mapping onto `ConsentBoundary` ("`safety-prompts` maps to **no** `ConsentBoundary` flag"), § Category values (`safety-prompts` "on by default"); `crates/ah-rest-server/src/manager_consent.rs` `consent_permits` today treats any category other than `none`, `safety-prompts` included, as consent to a prompt.

## NQ-2 (agent-harbor, from Q-702): Does "keep both commits" approve them, so that the "Proposed" marker in Tenant-Data-Moves' status line goes?

Q-702 said a "keep" removes the marker and names the operator and the date, but the broker's summary says "no spec edit needed", and confirmation sessions do not approve specs. The marker was left in place.

- Options: (1) Yes: replace "The source and target rechecks of Protocol step 7 and their part of test 4 are Proposed." with an approval naming the operator and 2026-11-30. (2) No: they stay Proposed until a separate approval.
- Evidence: `specs/Tenant-Data-Moves.md:3-9` (status note); `decisions/Q-702.md` "Drafted wording"; `decisions/answers-for-sessions.md` § Q-702.
