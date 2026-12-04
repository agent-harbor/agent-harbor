# Apply operator decisions to the specs (spec-review campaign)

You are `{{WINDOW}}`. The operator has answered the questions in `{{BATCH_DIR}}/decisions/` (each `Q-NNN.md` ends
with the answer in the operator's words and its date; `answers-for-sessions.md` there lists the decision and, where
drafted, the wording). Your job is to bring the specs to the ideal design those decisions describe, and to plan the
implementation work. `candidates.json` lists the `{{N_FIRST}}` findings (`cluster`, `title`, the owning question) that
these decisions unblock: they are `awaiting-decision` in the ledger. **The decisions are your work order; the findings
are only ledger entries to close.** `candidates.json` may list none (the findings are linked to their questions in a
later reconcile step): apply every decision in `decisions/` anyway, and never skip an edit because no finding names
it. A decision that no specification owns (a campaign or process choice already recorded in `decisions.md`) needs no
edit: say so in the report with the evidence.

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
   Before editing, check whether the specs at the head of the owning branch already carry the decision (an earlier
   session may have applied it): if so, edit nothing and record the existing commit.
4. **Close the loop.** Write `applied.tsv` in this directory, one line per question, tab separated:
   `Q-NNN`, the date, the spec commits (or `none: <reason>`), the gap record. The manager appends it to the real
   question file, and a later reconcile session reads it to resolve the findings that question blocked. Mark the
   findings in `candidates.json` in `resolutions.json`, if any.

Write `resolutions.json` here: a JSON list of `{"cluster", "title", "state", "ref"}`, one per finding in `candidates.json`
(`cluster` and `title` copied exactly): `resolved` with `ref` = the spec commit(s) and the gap record once landed;
`edit-pending` with the reason when the edit could not land (a failing gate, a conflict); `awaiting-decision` only per
step 1. Write `report.md`: per question, the decision, the commits, the gap record, what did not land and why. Follow
the rules of the confirmation brief (heavy-build lock, kill by PID, no `rm` in combined commands, no online reviews).
If you cannot continue, write `BLOCKED: <reason>` in `report.md`.

**CodeTracer marketing and website specs (operator, 2026-12-01, Q-1058; Offering-Map, Website-IA, Home-Copy, Rollout-Roadmap, pricing).** The codetracer.com site is already implemented and its online version was vetted more than these specs. Do not reset the specs to match the site (it is still a work in progress) and do not resolve a difference silently either way: compare with the live site, lean toward it (the outcome is expected to be closer to the site as it is today), and record each difference in your report and in the record or question you write. The operator's words are in `questions/answers-for-sessions.md` under the standing section at its top, once the broker has committed it.
