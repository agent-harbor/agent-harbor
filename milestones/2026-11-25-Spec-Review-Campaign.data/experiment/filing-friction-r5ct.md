<!-- cspell:disable -->

## 2026-11-29 The questions bound has no number, and the tracker is already over any smaller one

- Where: guides/Provisional-Issues.md § "Keep filing behind confirmation" ("Bound the questions more tightly"); guides/campaign.md `{{MAX_AWAITING_DECISION}}`.
- What happened: the batch brief gives the provisional bound (10) and no bound for awaiting-decision records. codetracer-pm already holds 10 `awaiting decision` records and 10 `provisional` records. Three findings that held (B3, B4, C5) need an owner decision, so I put them in `ledger-waiting.json` and did not file them.
- Expected: the brief fills `MAX_AWAITING_DECISION` the way it fills the provisional bound, and says whether the bounds count per tracker or per campaign.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: the manager sets the number for codetracer-pm.

## 2026-11-29 A finding demonstrated by comparison is filed `open` outside the provisional bound

- Where: batch brief, Stage C (the bound) against Stage D (move to `open` after a comparison); Provisional-Issues.md "Check it before you file it", step 1.
- What happened: the provisional bound was full. Two findings that held (B2, B5) were contradictions that a comparison over the documents demonstrates. I filed them `open` directly with the comparison, and they were never `provisional`, as batch r4ct1 did. The brief does not say whether this is allowed while the bound is full.
- Expected: one sentence saying that a finding measured or compared before filing does not count against the provisional bound.
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: confirm or forbid this in campaign.md.

## 2026-11-29 The pickaxe search of resolved records does not finish on a blobless clone

- Where: Recording-Issues.md "Searching the archive"; brief Stage A (`--filter=blob:none`).
- What happened: `git log --all -S 'BT-07' -- issues/` on a 12,979-commit blobless clone fetched blobs on demand and was still running after more than 2 minutes, so I stopped it. I searched resolved records another way: the names of the 1,447 deleted records (`git log --diff-filter=D --name-only`) and the subjects of the commits that touched `issues/`.
- Expected: the guide names a search that can be done on a blobless clone, or asks for a full clone without a filter when the pickaxe is needed.
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: add `git log --format=%s -- issues/ | grep` and the deleted-name list as the cheap first step.

## 2026-11-29 `specs/Spec-Writing.md` does not exist in codetracer-pm

- Where: brief Stage E ("the repository's `specs/Spec-Writing.md`").
- What happened: codetracer-pm keeps its specifications under `spec/` and has no `Spec-Writing.md` there or under `specs/`. I followed `guides/Spec-Driven-Development.md` alone.
- Expected: the brief names the per-repository guide only where one exists, or names the fallback.
- Category: prompt-gap
- Project-agnostic? no
- Follow-up: none.

## 2026-11-29 The same clusters are reviewed again, and most of their top findings are already filed

- Where: candidates.json, both clusters.
- What happened: 3 of the 10 `file_first` findings were already records filed from earlier runs of the same clusters (two of them earlier today). Another (C5) restates a rule that an earlier record's fix introduced the day before. Nothing in candidates.json marks the findings that an earlier batch already filed.
- Expected: the manager compares the candidates with the records that earlier batches filed for the cluster before it dispatches, or lists those records in the brief.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: dedupe candidates against the tracker's `Source` lines before dispatch.
