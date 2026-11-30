<!-- cspell:disable -->

# Friction notes, batch r3ap-batch-001

## 2026-11-29 The bound of 10 unconfirmed issues is already exceeded by other batches' records

- Where: task brief Stage C ("no more than 10 unconfirmed issues for this project in total"); campaign.md §1 step 7 ("What is already waiting? ... They count against your bounds").
- What happened: agent-harbor `issues/` on `agents` @ bf9436fee already holds 11 `provisional` records, 7 of them filed by other spec-review batches the same week. Read literally, no new provisional record may be filed by this batch at all.
- Expected: the brief to say whether the bound counts the tracker's existing provisional records (campaign.md says yes) or only this batch's filings, and whether a record moved to `open` by a document comparison frees a place.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: I applied campaign.md literally: findings that hold and need running software go to `ledger-waiting.json`; findings a comparison demonstrates are filed `open`, which does not count against the bound.

## 2026-11-29 "At most two sub-agents" versus "never other findings" for ten findings

- Where: task brief Stage B; Provisional-Issues.md "Bound the check"; check.md ("You are checking one claim").
- What happened: ten findings, at most two checker sub-agents, and each checker is to see "only the finding's text ... never ... other findings". Both cannot hold unless a checker is a fresh agent per finding (ten agents).
- Expected: the brief to say whether the cap is on concurrent or total agents.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: two checkers in total, five claims each, each told to judge each claim independently.

## 2026-11-29 Two trackers for one repository

- Where: Recording-Issues.md "Where the file goes"; agent-harbor-pm README "Deviation register".
- What happened: agent-harbor keeps 1248 records in its own `issues/`, while agent-harbor-pm's README says the in-repo directory is an unsettled deviation and to "search both places". The precedent filed agent-harbor findings in agent-harbor `issues/`. One finding of this batch (F10) was already resolved in agent-harbor-pm, not in agent-harbor.
- Expected: one declared tracker per repository.
- Category: guide-gap
- Project-agnostic? no
- Follow-up: filed in agent-harbor `issues/` per precedent; searched both trackers' open and resolved records.

## 2026-11-29 A fresh clone's pre-push gate needs a sibling checkout the brief does not mention

- Where: task brief Stage C ("`repro check` as the pre-push gate"); agent-harbor AGENTS.md "Landing on `agents`".
- What happened: after `repro hooks ensure --vcs .`, the first push of two docs-only issue records failed in `repro check` because `../reprobuild-llm-agent-packages` was missing (`repro.nim(149, 10) Error: the sibling checkout ... is missing`). The second attempt failed only because my uncommitted spec edit made the tree dirty. With the sibling cloned beside the checkout and the tree clean, the gate printed `repro check: OK` and the push went through. Nothing was bypassed.
- Expected: the brief, or Recording-Issues.md "Push immediately", to name the clone layout a filing session needs for the gate to run.
- Category: environment
- Project-agnostic? no
- Follow-up: none needed for this batch.

## 2026-11-29 A prompt finding whose spec fix is the whole fix

- Where: task brief Stage E ("Every spec commit must therefore name its gap record").
- What happened: F5 is about ah-lib workflow prompts. No code reads them (only `specs/ah-lib/ah-lib-file-inventory.md` lists them), so the edited text is the implementation and nothing remains to plan. I closed the record in the fixing commit, as Recording-Issues.md "Closing an issue is deleting its file" says. The brief does not say whether a record filed and closed by the same session counts as "moved to open".
- Expected: the brief to say how to count it.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: counted as filed open, then closed by the spec commit.

## 2026-11-29 Stage E asks for one owning place, but campaign.md and confirmation-pass.md are self-contained templates

- Where: task brief Stage E "Duplication"; ah-lib/workflows/issue-hunting/campaign.md §4 and confirmation-pass.md §3.
- What happened: the acceptance rules for a confirmer's answer are stated in both templates. Each is dispatched as a whole prompt with nothing beside it, so a pointer from one to the other would not reach the session. I edited both alike rather than de-duplicating.
- Expected: a rule for documents that are prompts.
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: proposed amendment in the report.
