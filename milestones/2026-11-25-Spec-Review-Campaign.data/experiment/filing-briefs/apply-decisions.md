# Apply operator decisions to the specs (spec-review campaign)

You are `{{WINDOW}}`. The operator has answered the questions in `{{BATCH_DIR}}/decisions/` (each `Q-NNN.md` ends
with the answer in the operator's words and its date; `answers-for-sessions.md` there lists the decision and, where
drafted, the wording). Your job is to bring the specs to the ideal design those decisions describe, and to plan the
implementation work. `candidates.json` lists the `{{N_FIRST}}` findings (`cluster`, `title`, the owning question) that
these decisions unblock: they are `awaiting-decision` in the ledger.

For each answered question, in order of how many findings it unblocks:

1. **Read the decision as written.** If the answer is ambiguous or contradicts a committed spec, do not guess: record the
   finding as `awaiting-decision` with the new question in `new-questions.md` (two sentences, options, evidence), and move on.
2. **Edit the owning specification** so it describes the ideal design only: no history, no "previously", no "fixed in", no
   mention of the review or the question (read `ah-lib/guides/Spec-Driven-Development.md` and the repository's
   `specs/Spec-Writing.md` first). Use the drafted wording when the Q file has it, adapting it to the document's style.
   Check the DRY rule: one owning place per rule, others point to it. A decision that touches several documents is one
   commit per owning document. Specs carry `Proposed`; you never approve one. Path-limited commits
   (`git commit --only -- <paths>`), multiline Conventional Commits explaining why, no attribution trailers.
   Land through the repository's own rules (spec repositories `latest`: fast-forward push; product repositories: the
   `agents` branch, `repro check` as the pre-push gate, never `--no-verify`; for agent-harbor use the landing queue as
   its AGENTS.md describes).
3. **Plan the gap.** Every spec commit names an issue record or a milestones file describing how to get from today's
   implementation to the described design, or the evidence that none is needed. Where the gap is observable behaviour
   a test can exercise and the test is cheap, add a strict expected-failure test in the owning repository
   (`guides/Provisional-Issues.md`, "Where the failing test lives"). A document-only fix needs no test.
4. **Close the loop.** Append to the Q file's end `Applied: <date> <commits> <gap record>`, then mark the findings.

Write `resolutions.json` here: a JSON list of `{"cluster", "title", "state", "ref"}`, one per finding in `candidates.json`
(`cluster` and `title` copied exactly): `resolved` with `ref` = the spec commit(s) and the gap record once landed;
`edit-pending` with the reason when the edit could not land (a failing gate, a conflict); `awaiting-decision` only per
step 1. Write `report.md`: per question, the decision, the commits, the gap record, what did not land and why. Follow
the rules of the confirmation brief (heavy-build lock, kill by PID, no `rm` in combined commands, no online reviews).
If you cannot continue, write `BLOCKED: <reason>` in `report.md`.
