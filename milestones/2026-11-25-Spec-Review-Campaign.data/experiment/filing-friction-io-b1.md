<!-- cspell:disable -->

# Friction notes io-b1

## 2026-11-29 candidates.json carries no finding text

- Where: candidates.json, every `file_first` and `deferred` entry
- What happened: `fields` is `{}` for all 27 findings; one title is truncated to "exit race." (n=9; the full title is "Linux's first-empty-sweep rule has an unclosed fork/exit race."). The problem/trigger/fix exist only in answers/<cluster>.md, which the task says not to hand to checkers.
- Expected: `fields` holding Problem/Trigger/Fix, or a rule saying where the finding text comes from.
- Category: tool-defect
- Project-agnostic? yes
- Follow-up: I extracted only the numbered paragraph of each finding from the answer (no preamble, no other findings) and gave that to the checker. Fix the bundle/candidate extractor so `fields` is parsed (the answer uses inline **Trigger:** / **Fix:** markers, not separate lines).

## 2026-11-29 "Move the record to open" vs the tracker's own vocabulary

- Where: task step D; guides/Provisional-Issues.md lifecycle; reprobuild-pm Provisional-Issue-Lifecycle.md §2
- What happened: the governing tracker (reprobuild-pm) spells the demonstrated state `confirmed`, not `open`, and uses Markdown records with a header table, not `.org`. `ah lint` applies to `.org` records only.
- Expected: the task to defer to the tracker's spelling, as Provisional-Issues.md "Trackers and filing guides with their own shape" says.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: I used `confirmed` and the tracker's Markdown shape; no `ah lint` run (no `.org` record written).

## 2026-11-29 Which existing records count against the "10 unconfirmed for this project" bound

- Where: task step C bound; guides/campaign.md §1.7
- What happened: the tracker governs many projects; "for this project" has to be decided by reading each provisional record's `Observed in`. 204 provisional records exist; 3 name io-mon as the observed repository (one more names io-mon only as a secondary commit under nim-shm-gset).
- Expected: a rule for attributing an existing record to a project in a shared tracker.
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: counted the 3 whose `Observed in` names io-mon; capacity 7.

## 2026-11-29 "At most two sub-agents" vs "a checker sees only its finding"

- Where: task step B; guides/campaign.md §3.2.3
- What happened: two sub-agents for ten findings means each sees five findings, which the same step forbids ("never ... other findings").
- Expected: the cap read as concurrency.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: ran one fresh checker per finding, never more than two at a time, each in its own worktree set under a fresh mktemp -d.

## 2026-11-29 Partial (blob:none) clones make the archive search very slow

- Where: Recording-Issues.md "Searching the archive"; task step A ("for example git clone --filter=blob:none")
- What happened: `git log -G` over issues/ in a blob:none clone of reprobuild-pm fetched blobs one by one and did not finish in 2 minutes for one term. A full bare clone took 4 s and 82 MB.
- Expected: the guide to say that pickaxe searches need the blobs (full clone, or `git fetch --refetch` without filter).
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: kept blob:none clones for work trees and used full bare clones for the archive search.

## 2026-11-29 A checker could not read the sibling that held the defeater

- Where: task step B ("each given only the finding's text ... and the repositories"); guides/check.md "Where to read"
- What happened: F7's checker upheld a gap in io-mon's description of the nim-shm-gset insert. The implementation it described lives in nim-shm-gset, which was not in the checker's working copy; it said so under `not_examined`. Reading nim-shm-gset at the pinned 803a4faa showed the claim cannot occur (the record is written before the one release CAS that publishes it), so the session overrode the verdict.
- Expected: the preflight to give checkers the pinned revisions of every sibling the cited documents describe, not only the repositories that own the documents.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: recorded both verdicts in checks.json (`checker_verdict`, `verdict`, `session_defeater`).

## 2026-11-29 Step E and the tracker's "confirmed by comparison"

- Where: task steps D/E; reprobuild-pm Provisional-Issue-Lifecycle.md §2 ("An adversarial test fails on the current code")
- What happened: the tracker's `confirmed` means a test failed; step D asks for a comparison over the documents to count as the demonstration. F1's contradiction (doc says grades are interest-invariant, the repo's own test and code say they are not) is shown by a grep, while its behaviour still needs a run. I filed it `confirmed` with a qualifier saying the behaviour test is owed, instead of splitting it into two records.
- Expected: the guide to say whether a contradiction settled by comparison, inside a finding whose behaviour is unrun, is split or filed once.
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: none; the operator may prefer a split.

## 2026-11-29 The spec to improve for an io-mon finding lives in a product repository

- Where: task step E; Spec-Driven-Development.md
- What happened: io-mon's normative text for F1 is `docs/contributors/event-interest-filter.md` in the public product repository (landing on `agents` behind `repro check`), while reprobuild-pm's milestones record the DA-5 decision that kept `ecProcessTree` membership unchanged. The ideal-design edit would reverse that recorded decision, so I did not make it and left a proposed amendment.
- Expected: step E to say whether a design document in a code repository counts as "the owning specification", and what to do when the ideal design contradicts a landed, recorded decision.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: amendment in report.md for the owner.
