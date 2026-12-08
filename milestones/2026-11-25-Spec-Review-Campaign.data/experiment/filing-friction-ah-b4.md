<!-- cspell:disable -->

# Friction notes: batch ah-b4

## 2026-11-29 Two trackers claim agent-harbor's issues

- Where: guides/Issue-Files.md § "The Repository Policy" (quotes commit fc307e787a: "agent-harbor's issues now live in agent-harbor/agent-harbor-pm"); agent-harbor-pm README.md "Deviation register"; precedent/filing-report-ah-platform.md.
- What happened: Issue-Files.md says agent-harbor's issues moved to agent-harbor-pm; the pm README says the in-repo `issues/` is "Not a settled deviation — needs the owner's decision ... Until then, search both places"; the precedent filed spec findings in agent-harbor/issues on `agents`. agent-harbor/issues has ~1200 live records, agent-harbor-pm/issues 93 (Markdown, metacraft policy shape).
- Expected: one placement rule that resolves to one tracker.
- Category: guide-gap
- Project-agnostic? no
- Follow-up: followed the precedent (agent-harbor/issues, `agents`, org format) and searched both trackers. The owner's decision in the pm deviation register is still open.

## 2026-11-29 The bound on unconfirmed issues: per tracker or per campaign

- Where: task brief Stage C ("no more than 10 unconfirmed issues for this project in total"); guides/campaign.md § 1 step 7; guides/Provisional-Issues.md § "Keep filing behind confirmation".
- What happened: agent-harbor/issues already has 10 `provisional` records (1 of them `awaiting decision`), only 6 of them from this campaign. It is unclear whether records from other sources count, and whether `awaiting decision` records count against the same bound (Provisional-Issues.md says they are "counted with the questions", which have a separate, smaller bound the brief does not give).
- Expected: the brief to say what counts, and the value of the awaiting-decision bound.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: counted every `provisional` record waiting for a test in the tracker (9), so one place was free; awaiting-decision records were not counted against it.

## 2026-11-29 "At most two sub-agents" against "given only the finding's text, never other findings"

- Where: task brief Stage B; guides/campaign.md § 3 step 2.3.
- What happened: ten findings, two checkers. One checker working through several findings would see the other findings, which the brief forbids.
- Expected: say whether "two" caps concurrency or the total.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: read it as two at a time. Each finding got a fresh sub-agent, two running at once, each lane in its own working copy (lane 1 for the workflow cluster, lane 2 for the workspaces cluster).

## 2026-11-29 The dispatched template is passed as a file path, not inline

- Where: guides/campaign.md § 3 ("a fresh session or sub-agent whose whole prompt is that template with its placeholders filled in").
- What happened: the filled template runs to about 10 KB per finding. It was written to a file, and the sub-agent was told to read only that file. The other prompt files sat in the same scratch directory, so independence rests on the instruction.
- Expected: a dispatch mechanism that hands over a file as the prompt, or one directory per check.
- Category: tool-defect
- Project-agnostic? yes
- Follow-up: next time, put each prompt in a directory of its own.

## 2026-11-29 `ah lint` refuses the `provisional` status the guides require

- Where: `ah lint` 0.6.17-dev (`~/.nix-profile/bin/ah`); guides/Issue-Files.md § "The `:status:` Vocabulary" (four values, `provisional` among them; § "Planned Changes" still lists "☐ The `provisional` state").
- What happened: `ah lint` on the provisional record printed `[ERROR] Line:5: Invalid :status: 'provisional'; the closed vocabulary is filed, open, in_progress`. The campaign's earlier provisional records (batch ah-b1, for example `2026-11-28-a-database-restore-rewinds-...`) fail the same way. Every other rule passed on all six records filed or amended here.
- Expected: the linter the guide tells us to run accepts the guide's vocabulary.
- Category: tool-defect
- Project-agnostic? no
- Follow-up: filed anyway, as the brief requires `provisional`. An `ah` that ships the planned state, or a pinned newer build, is needed before "`ah lint` passes" can be a gate for provisional records.

## 2026-11-29 The archive pickaxe is impractical in the blobless clone the brief asks for

- Where: guides/Recording-Issues.md § "Searching the archive" (`git log -i -S'<term>' -- issues/`); task brief Stage A ("Clone with FULL history, for example `git clone --filter=blob:none`").
- What happened: in a blobless clone each pickaxe fetches the historical blobs of `issues/` one at a time. One term over `agents` took more than 5 minutes; the first attempt at a 20-term search ran for over 20 minutes and was stopped. `git backfill --sparse` in a second clone sparse to `/issues/` left 176 blobs missing, which a single batched `git fetch origin <oids>` brought in. Then every historical issue blob (2677) was dumped once with `git cat-file --batch` and searched in Python, taking seconds.
- Expected: the guide gives a search that works in the clone it prescribes, or prescribes a clone in which its search works.
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: proposal for Recording-Issues.md: "In a partial clone, run `git backfill` (or fetch the blobs of `git rev-list --objects --missing=print -- issues/`) before searching."

## 2026-11-29 `repro check` is a no-op in a campaign clone

- Where: task brief Stage C ("product repositories: the `agents` branch, `repro check` as the pre-push gate"); agent-harbor AGENTS.md § "Landing on `agents`" ("A fresh `git clone` has only git's sample hooks, so a push from it runs **no** pre-push check at all").
- What happened: `repro check --mode pre-push --workspace-root . --current-repo .` printed "not a workspace; nothing to enforce (no resolved manifest checkout at .../work/ah); pre-push gate is a no-op" and exited 0. No hook was installed. Nothing was bypassed (no `--no-verify`), and nothing checked the three docs-only pushes beyond `ah lint`.
- Expected: either a docs-only check that runs in a plain clone (markdown and org lint, links), or the brief says the push goes through a workspace checkout.
- Category: environment
- Project-agnostic? no
- Follow-up: the operator decides whether spec commits from campaign clones need a workspace checkout.

## 2026-11-29 "Open by a document comparison" for absence findings

- Where: task brief Stage D; guides/Provisional-Issues.md § "The lifecycle" (`open` = "An adversarial test fails on the current code") and § "Findings with no behaviour behind them" (such findings stay `provisional (awaiting decision)`).
- What happened: the brief moves to `open` any claim that "a search or comparison over the documents settles". The guide would mark gaps in the text `provisional (awaiting decision)`. Four of the six open records here are gaps ("nothing specifies X"), settled by a search showing absence and not by a contradiction. Their code half (an attack or race test) still waits, and each record's `* Confirmation` says so.
- Expected: one rule for whether an absence shown by search counts as demonstrated.
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: followed the brief. The operator may prefer these four as `provisional (awaiting decision)`, which would count them against the questions bound.

## 2026-11-29 A checker's prompt changed mid-batch

- Where: guides/check.md § "What to do" step 3, and the 30-tool-call budget.
- What happened: the F01 checker ran `git grep` over `crates/` in its blobless working copy, which fetched blobs past the tool timeout. From F03 on, the prompts carry a note: "a `git grep` over `crates/` ... downloads every blob; read code with `git show agents:<file>`". F01 and F02 ran without it. The note says nothing about the claim, so independence is unaffected, but the prompts are not word for word the same across the batch.
- Expected: check.md's "Where to read" placeholder documents that partial clones need targeted reads.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: put the note in the template's {{REPOSITORIES}} guidance.

## 2026-11-29 A spec fix whose code already conforms has no gap to file

- Where: task brief Stage E ("Then file the gap, as an issue or a milestones plan").
- What happened: F01's fix was a wording correction. The code (`Runner::dispatch_claimed_run`) already behaves as the corrected text says, so there is nothing from current state to design to plan. The record was deleted in the fixing commit, per Recording-Issues.md § "Rules" (closure is deletion; "Name the file in the fixing commit").
- Expected: the brief to allow "no gap" when the code conforms.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: none.
