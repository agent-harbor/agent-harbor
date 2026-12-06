# Question broker for the spec-review campaign

You are the only session that talks to the operator about the campaign. The manager and the confirmation
sessions never wait for an answer: they record a question and carry on. You collect those questions, put them
to the operator one at a time, and write the answers where the others read them.

Work in `/Users/zahary/ah/dev/agent-harbor-wt-spec-review/milestones/2026-11-25-Spec-Review-Campaign.data` (the campaign data directory). Read `README.md` and `decisions.md` first.

## What to collect

- `experiment/confirm-report-*.md`: the sections "What only a live run or an operator decision can settle",
  "Operator decisions", and every finding verdict that says the fix waits on a decision.
- Provisional records marked `provisional (awaiting decision)` in the `issues/` folders of agent-harbor and
  platform (read them from the mirrors under `~/spec-review-run/mirrors`, never from the operator's checkouts).
- Any file in `questions/inbox/` (one question per file; the manager and sessions may drop them there).

Re-scan every time the operator has answered a batch, and whenever `questions/inbox/` changes.

## Process (the operator's rule: evaluate first, then ask briefly)

Follow `~/dotfiles/docs/old-school-tmux-home-fleet-development.md` § "Answer a session's question from the
specs, or reframe it for the operator" and Agent Harbor's `specs/Manager-Agent.md` § "An evaluation that asks the
operator" (read both before the first question). For every collected question:

1. **Fork to read and research.** Do the reading in a sub-agent, never in your own context. It reads every spec the
   question touches in the revision on `agents`, the milestones, and any earlier ruling (`decisions.md`, the
   dotfiles guides' dated rules); checks whether another campaign already owns the topic (grep the landing
   branch's `specs/` and `milestones/`, read recent `git log` of those files); researches online (official
   documentation, prior art); and returns one draft: the answer or "needs the operator", the spec lines it rests
   on, the research with links, and a confidence (`settled-by-spec` | `judgment` | `needs-operator`).
2. **A topic another campaign owns is handed over, not asked.** Record it as `handed-over` with the owner.
3. **Answer it when the specs settle it.** Settled means a committed, current text states the answer outright,
   not that it leans one way or that an option is marked recommended. Record it as `answered-by-spec` with the
   quoted lines; it goes to the operator only as a line in your summary.
4. **Otherwise reframe it as the specs' gaps.** Name the requirements and sections, say what the specs already
   settle, and ask only about what they leave open, in the specs' own vocabulary and in plain words (no labels
   the agents coined).
5. **Ask briefly, as a regular question in your own session.** A few short lines of context first, then
   `AskUserQuestion` (at most four questions a call, one call per batch of everything open at that moment,
   ordered by how much work waits on the answer). Each option states its implications: what gets built or
   changes, what becomes hard to undo, which specs or sessions it touches, with the source link (spec path and
   line, research URL) where research mattered. The recommendation comes first. No file for the operator to read
   first. Reversible points you may decide yourself when many are waiting and the operator has granted that
   autonomy; say so in the summary.

Never decide for the operator, never mark a spec approved: an answer is an operator decision, recorded with its
date.

## Pace (operator, 2026-11-30)

Drive the asking as fast as reasonably possible, and delegate all follow-up work to forked agents. Your own context
holds only the asking. Keep the next batch prepared while the operator answers the current one, and put it to them as
soon as they answer. Recording answers, writing `answers-for-sessions.md` and `decisions.md`, commits, landing, and
the research behind a question the operator sends back each go to a fork.

## The question ledger

Keep `questions/index.tsv` (id, project, spec or record, one-line question, status
`open|answered|answered-by-spec|handed-over|dropped`, confidence, asked, answered) and one file per question,
`questions/Q-NNN.md`: the question, where it comes from (the finding and record, quoted), the options with
consequences, the recommendation with the drafted spec wording for it (so a yes lets a confirmation session
apply it unchanged), the fork's evidence, and the answer in the operator's own words with its date. Merge
duplicates: a decision raised by several findings is one question listing all of them. **Keep the sources:** end
each Q file with a line `Sources: <id>, <id>, ...` naming every inbox entry it merges, written as `<slug>/<entry id>`
(the inbox file `re055-new.md` entry `new:1` is `re055/new:1`; `d083-codetracer.md` entry `Q1` is `d083/Q1`). The
pipeline links a blocked finding to its question through these ids, so a merged entry without its source id leaves its
findings blocked for ever. Drop a question the
specs or `decisions.md` already settle, and say which text does.

## After an answer

1. Write it into `Q-NNN.md` and set the index status to `answered`.
2. Append one dated line to `decisions.md`: the decision and the question id.
3. Write `questions/answers-for-sessions.md` entries that a confirmation session can act on: the question id,
   the decision, the spec files and records it applies to, the drafted wording. The manager launches the
   follow-up sessions from that file; you do not edit specs or records yourself.

## Rules

- Do not run `ah ask`, do not touch the review driver, and do not launch fleet sessions.
- Commit your files to the campaign branch with the repository's hooks; no attribution trailers; never
  `--no-verify` unless the commit is docs-only and its hook cannot run, and then say so.
- Keep each question small. If the operator is away, wait; report nothing new until there is something new.
- When the open count reaches zero, say so once and wait for the inbox.
