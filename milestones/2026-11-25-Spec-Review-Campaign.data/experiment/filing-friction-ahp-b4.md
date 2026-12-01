<!-- cspell:disable -->

## 2026-11-29 A comparison-settled finding is filed open directly, not provisional then open

- Where: task Stage C ("File what holds as `provisional` issues") and Stage D ("move the record to `open`"), against guides/Provisional-Issues.md "An issue that was measured rather than read was never provisional" and § "Check it before you file it" step 5.
- What happened: both trackers (platform/issues, agent-harbor/issues) already held 10 provisional records, so the bound was reached before the first finding. F01 and F03 were settled by a document comparison, so they were filed straight to `open` with the command and output, never passing through `provisional`.
- Expected: one rule saying whether the unconfirmed bound applies to a finding that is confirmed before it is filed. The task's C-then-D order suggests a provisional commit first, which would have broken the bound for a moment.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: say in campaign.md that a finding demonstrated before filing does not count against MAX_UNCONFIRMED and is filed `open`.

## 2026-11-29 "This project" for the unconfirmed bound spans two trackers

- Where: task rule "no more than 10 unconfirmed issues for this project in total"; project `agent-harbor__platform`.
- What happened: the cluster's documents live in two repositories with separate trackers (platform 10 provisional, agent-harbor 10 provisional, where a sibling batch also files). It is unclear whether the bound is 10 per tracker or 10 across both, and whether the sibling batch's records count.
- Expected: the bound names the tracker(s) it counts.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: make {{MAX_UNCONFIRMED}} per tracker, and list the trackers in {{TRACKER}}.

## 2026-11-29 `git log -S` over a blobless clone fetches one blob at a time

- Where: Recording-Issues.md § "Searching the archive"; task Stage A "Clone with FULL history, for example `git clone --filter=blob:none`".
- What happened: the pickaxe over agent-harbor `issues/` (1233 live files, about 8000 commits) lazily fetched each historical blob. After about 6 minutes it had created about 1950 pack files and had not finished one term. Adding the local reprobuild clone pool (~/.cache/reprobuild/clones/.../agent-harbor.git/objects) as an object alternate made it complete.
- Expected: the guide recommends a clone with blobs for `issues/` history (for example `git clone --filter=blob:none` followed by `git backfill` limited to `issues/`, or a reference clone).
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: add the backfill or alternates step to "Searching the archive".

## 2026-11-29 `repro check` is a no-op in a standalone clone of a product repository

- Where: task Stage C "product repositories: the `agents` branch, `repro check` as the pre-push gate".
- What happened: `repro check --mode pre-push --pushed-refs <file>` in the fresh platform clone printed "not a workspace; nothing to enforce (no resolved manifest checkout ...); pre-push gate is a no-op" and exited 0. Nothing ran. The commits were docs-only (issues/ and specs/ Markdown), and no hook was installed in the clone.
- Expected: either the filing is done from a workspace checkout so the gate runs, or the prompt says that docs-only pushes from a plain clone skip it.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: state where filing sessions clone product repositories so that the gate is real.

## 2026-11-29 No guide says what "file the gap" means when the spec change closes the defect

- Where: task Stage E "Then file the gap, as an issue or a milestones plan".
- What happened: for F03 the spec amendment removed the contradiction, and the code already matched the amended text, so no implementation gap was left. I kept the record open, with a qualifier pointing at the amendment, until the owner reviews it, because an agent may not approve a spec. The repository's own practice (agent-harbor a643447477) deletes the record in the commit that fixes the spec.
- Expected: one rule saying whether an agent-amended, not-yet-reviewed spec fix closes the record.
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: say so in Provisional-Issues.md "Closing" or in campaign.md.
