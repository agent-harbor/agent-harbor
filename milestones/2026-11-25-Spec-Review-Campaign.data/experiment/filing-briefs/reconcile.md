# Reconcile finding states (spec-review campaign)

You are `{{WINDOW}}`. Several confirmation sessions already checked findings and wrote reports, but the pipeline has no
record of what became of each finding. Your only job is to write that record, from evidence. You edit no spec, file no
issue and run no review.

`{{BATCH_DIR}}` holds, per earlier session, `reports/<slug>/` with its `report.md`, `checks.json`,
`candidates.json` and `ledger-waiting.json` (when it had them), and the questions the operator has answered or not
in `questions/` (`index.tsv`, one `Q-NNN.md` each, `answers-for-sessions.md`). `candidates.json` here lists the
`{{N_FIRST}}` findings (`cluster`, `title`) whose state you must record: they were checked, and their outcome is not
recorded.

For each finding, read its report, its entry in `checks.json`, and (when the report names a spec commit) verify the
commit exists and touches the cited document: `git -C <repo mirror> log --all -1 --format=%H <sha>` on the
partial mirrors under `~/spec-review-mirrors` if present, else `gh api`. Then record one state, using
the contract below. A finding about a design that mirrors or consumes another repository's specification (a front-end design in one repo,
the product spec in agent-harbor): before recording `awaiting-decision`, check the other repository's newest spec (for
agent-harbor, `origin/agents`); if that spec already settles the point, the design follows it, so record the finding as
`edit-pending` (the design document is to be brought in line), not as a question for the operator. Do not guess: a finding whose outcome you cannot establish is `checked`
(left as it is) with the reason in `ref`.

- `resolved`: the finding does not hold, is `already specified`, is a duplicate, was moved to the ledger below the bar, or its spec
  commit landed and its gap record (issue or milestone) exists. `ref` names which.
- `provisional`: a provisional issue record exists for it (`ref` = the record path in the owning repository).
- If the covering question's `Q-NNN.md` ends with an `Applied:` line, the decision is already in the specs: verify
  the commit and record `resolved` (`ref` = the commits and the gap record), never `awaiting-decision`.
- `awaiting-decision`: it holds, no applied decision covers it, and the report says the ideal design needs an operator decision. `ref` = the Q id in
  `questions/index.tsv` that covers it (match by the decision asked, not by wording); if no question covers it yet,
  write a new entry to `new-questions.md` (the question in two sentences, the options, the report quoted) and use
  `new:<n>` as `ref`.
- `edit-pending`: it holds, is decided (the report or a Q answer says what to write) and no spec commit landed.
  `ref` = what is owed.

Write `resolutions.json` in this directory: a JSON list of `{"cluster", "title", "state", "ref"}`, one entry per finding in
`candidates.json`, `cluster` and `title` copied exactly. Also write `report.md`: the counts per state, and the findings
you left `checked` with why. Do not edit anything else. No attribution trailers; path-limited commits do not apply
(you commit nothing). Kill processes by PID, never `pkill`. If you cannot continue, write `BLOCKED: <reason>` in `report.md`.

**CodeTracer marketing and website specs (operator, 2026-12-01, Q-1058; Offering-Map, Website-IA, Home-Copy, Rollout-Roadmap, pricing).** The codetracer.com site is already implemented and its online version was vetted more than these specs. Do not reset the specs to match the site (it is still a work in progress) and do not resolve a difference silently either way: compare with the live site, lean toward it (the outcome is expected to be closer to the site as it is today), and record each difference in your report and in the record or question you write. The operator's words are in `questions/answers-for-sessions.md` under the standing section at its top, once the broker has committed it.
