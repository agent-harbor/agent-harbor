<!-- cspell:disable -->

# Friction notes, batch ahp-b1 (agent-harbor/platform)

## 2026-11-28 "At most two sub-agents" versus "one finding per checker"

- Where: session brief, stage B; guides/check.md ("You are checking one claim")
- What happened: the brief caps checkers at two and also says each checker is given only the finding's text, "never ... other findings". Ten findings and two checkers cannot satisfy both if a checker is one long-lived agent.
- Expected: say whether the cap is on concurrency or on the number of agents.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: read the cap as concurrency: ten fresh checkers, one finding each, at most two running at a time, alternating between two working copies (A, B).

## 2026-11-28 The platform tracker has its own Markdown record shape and no written filing guide

- Where: agent-harbor/platform `issues/` (Markdown records with a `| Status | Recorded | Observed in | Area |` header table); guides/Provisional-Issues.md § "Trackers and filing guides with their own shape"
- What happened: the brief says "in its record format (Issue-Files.md; run `ah lint` on `.org` records)". Platform records are `.md` with a header table, not Issue-Files `.org`; platform has no filing guide that names a status vocabulary, so nothing says whether `provisional` is admitted.
- Expected: a pointer to the tracker's guide, or a rule for trackers that have a shape but no written guide.
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: followed precedent (platform records are `.md` in `issues/` on `agents`) and the guide's "any other record" column: `Status` row `provisional`, plus `Kind`, `Severity`, `Source` rows and a `## Confirmation` section at the end. `ah lint` not applicable (not `.org`).

## 2026-11-28 `repro check` in a standalone platform clone is a no-op

- Where: brief stage C ("product repositories: the `agents` branch, `repro check` as the pre-push gate")
- What happened: `repro check --mode pre-push --pushed-refs <file>` printed "not a workspace; nothing to enforce ... pre-push gate is a no-op" and exited 0. The clone has no hooks installed. The platform's `.pre-commit-config.yaml` Markdown hooks (prettier, markdownlint) need the parent agent-harbor checkout and skip without it.
- Expected: a way to run the gate on a full-history clone made for filing, or a statement that docs-only pushes from such a clone use a named substitute.
- Category: tool-defect
- Project-agnostic? yes
- Follow-up: did not count it as passed. Ran the substitutes by hand: prettier 3.8.3 (nixpkgs) with the parent's `.prettierrc.json`, and markdownlint-cli2 0.21.0 with the parent's `.markdownlint-cli2.yaml`, on every file I changed (0 errors; prettier rewrote the record tables). `ah lint` on the two `.milestones.org` files (0 errors; one warning at Platform-Commercial.milestones.org:1955 that is older than this batch). cspell was not run. `specs/Platform-Commercial.md` already fails `prettier --check` at the base commit ccef306, so I did not reformat it.

## 2026-11-28 Stage order "file provisional, then D moves to open" versus "a measured finding is filed open"

- Where: brief stages C/D; guides/Provisional-Issues.md § "Check it before you file it", step 1
- What happened: for three findings (two documents that disagree; a spec against code), the comparison was cheap. I ran it before filing, so under the guide they were filed `open` straight away and never existed as `provisional`.
- Expected: the brief's counters ("filed as provisional", "moved to open") assume a two-step path.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: the report counts them as "filed open (confirmed by comparison before filing)".

## 2026-11-28 A held finding that a plan already lists

- Where: brief stage B verdict vocabulary; Provisional-Issues.md step 3 ("A finding that a plan lists as work still to do is not an issue")
- What happened: ADM-4 held as a gap, but the runbook itself defers it to agent-harbor's Hosted-Tenant-Isolation M10 (`blocked`, owner decision). That plan lives in another repository (agent-harbor), not in platform. The checker could not read it from its working copy.
- Expected: the verdict list has no "holds, already planned" entry, and the checker's brief names only one repository.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: recorded the checker verdict as `holds` and the disposition as "already specified (planned)", with the M10 quote; not filed. The finder's remedy is reported as one candidate answer to M10's decision.

## 2026-11-28 Where the gap goes after a confirmed spec contradiction is fixed

- Where: brief stage E ("Then file the gap, as an issue or a milestones plan"); Provisional-Issues.md § "Findings with no behaviour behind them" ("the issue is closed in the commit that makes it")
- What happened: for each of the three spec edits, the open record was closed in the spec commit. The remaining implementation gap was either already a plan deliverable (force sign-out in ECP EAC-1; the seat true-up in the Platform-Commercial single seat-charge model), or new (the accrual sweep against the rewritten § 6).
- Expected: guidance on whether an existing plan deliverable that lacks a matching verification counts as "the gap is filed".
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: added one verification entry to each existing plan (two commits). Filed a new provisional issue for the code gap that no plan covered.
