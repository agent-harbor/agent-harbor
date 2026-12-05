<!-- cspell:disable -->

# Friction notes, r5mdg

## 2026-11-29 The archive search is unusably slow in a blobless clone

- Where: Recording-Issues.md § Searching the archive; the brief's "Clone with FULL history, for example `git clone --filter=blob:none`".
- What happened: `git log -i -S<term> -- issues/` in a `--filter=blob:none` clone of metacraft-pm fetched blobs one at a time; one term had not finished after several minutes. A bare full clone (`git clone --bare`, about 2000 commits) answered sixteen terms in well under two minutes.
- Expected: the guide to say that `-S`/`-G` need blobs, and to recommend a full (or `--filter=blob:none` plus a one-off `git fetch` of the blobs of `issues/`) clone for the archive search.
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: add one sentence to § Searching the archive.

## 2026-11-29 The same cluster is reviewed again and again, and most findings are rediscoveries

- Where: campaign.md (batch dispatch), cluster policies-ci-build-nix.
- What happened: this is at least the fourth deep-think review of this cluster. Four of ten file_first findings (1, 4, 5, 6) already had open records; finding 5's record now holds four sightings. Each rediscovery costs a check and a dated append that adds little.
- Expected: the bundle for a re-review carries the titles of the open records on its documents (as data the reviewer is told not to re-report), or the manager drops findings that match an open record's area and claim before dispatch.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: manager decision.

## 2026-11-29 A finding that holds in part but falls below the bar has no verdict of its own

- Where: brief, Stage B verdicts; check.md `clears_bar`.
- What happened: finding 8 was `CORRECTED` with `clears_bar: false`. The brief's verdicts (`holds`, `holds in part`, `does not hold`, `already ...`) have no slot for "true but below the bar". I recorded `does not hold (below the bar)` and counted it as rejected.
- Expected: one named verdict for this case, so that the campaign's precision figure counts it the same way in every batch.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: manager decision.

## 2026-11-29 Spec status markers are not approval statuses

- Where: brief, Stage E ("if the text carries a status, it says `Proposed`, never `Approved`").
- What happened: ci-workflow-standards.md and ci-shared-dev-env.md carry implementation-status markers ("✓ Implemented", "⚠ Target state ... pilot in progress"), not approval statuses. I left them as they are.
- Expected: the brief to say that the rule concerns approval statuses only.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: none needed if the reading is right.
