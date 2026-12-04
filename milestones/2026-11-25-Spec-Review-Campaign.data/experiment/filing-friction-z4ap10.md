<!-- cspell:disable -->

# Friction notes, batch z4ap10 (agent-harbor/platform)

## 2026-11-29 The bound on unconfirmed issues was full at dispatch (third batch in a row)

- Where: brief Stage C ("no more than 10 unconfirmed issues for this project in total").
- What happened: platform `issues/` at `48c7ebd` holds 7 `provisional` and 3 `provisional (awaiting decision)` records; agent-harbor `issues/` at `8b3c12e154` holds 10 `provisional` and 1 `provisional (awaiting decision)`. Batches x2bap7 and y4ap9 reported the same state today. Nothing of this batch can be filed `provisional`; only findings demonstrated by a comparison over the documents can be filed (`open`), and the rest goes to `ledger-waiting.json`.
- Expected: the manager checks the bound before dispatching a filing batch, or the brief says the batch files `open` records and ledger entries only.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: check the bound at dispatch; say whether agent-harbor's own records count against this project's bound.

## 2026-11-29 The same cluster was reviewed and filed by an earlier batch, and a sibling batch runs on it now

- Where: brief Stage A; `candidates.json` `clusters: ["review-methodology-and-primers"]`.
- What happened: platform already carries two records of this cluster from batch `ahp-b4` (the Executor-row alias, the seam-bundle composition) with spec amendments `68efb7c` and `a57c071`; batch y4ap9 (running now, same clone base `48c7ebd`) also has `review-methodology-and-primers` in its cluster list. The re-review ran on the amended text, so its findings must be deduplicated against those records and against y4ap9's unpushed local commits, which no tracker search sees while the HOLD keeps them local.
- Expected: one project-wide ledger of held/local work, or the brief names the sibling batches whose local commits to search.
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: merge per-batch ledgers and pending-push lists into one per project.

## 2026-11-29 The brief's Stage D and the guide's bar disagree on a demonstrable but low contradiction

- Where: brief Stage D ("A finding about two documents that disagree ... is demonstrated by running that comparison ... move the record to `open`"); `guides/check.md` step 4 and `guides/campaign.md` § 3.2.4 ("`clears_bar` false: do not file").
- What happened: F1 (Glossary `org_id` vs Architecture Map `tenant_id` as the canonical column) is a real contradiction a grep settles, but the checker rated it low and `clears_bar: false`. Under the brief it is filed `open` and edited; under the guide it goes on the document's corrections list. I followed the guide and listed the edit as a proposed correction.
- Expected: the brief says that the bar applies before Stage D, or that a comparison-demonstrated contradiction is filed whatever its severity.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: one sentence in the brief.

## 2026-11-29 The reviewer was given the index without the specs it indexes

- Where: bundle `review-methodology-and-primers` (Glossary, Superseded-Models, Review-Methodology, Platform-Architecture-Map).
- What happened: seven of ten findings fault the one-page Architecture Map (which says of itself "It is **not** a re-explanation of any subsystem") or the Glossary for not specifying what the owning specs it points to do specify (ECP §1.2/§2.2, Platform-Threat-Model §4/§6, Platform-Commercial billing segments, Agent-Session-Supervision, Organizations-and-Teams, Task-Resource-Management). Every one was rejected as a reviewer miss. The cluster's precision is 0/10 held in full.
- Expected: an index-only cluster is reviewed for internal consistency and for agreement with its owners, with the owners in the bundle, or not reviewed as a design.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: drop primer/glossary-only clusters from design review, or bundle each with the specs it routes to and tell the reviewer the map defers to them.

## 2026-11-29 `git worktree remove` accepts a path suffix, so a short relative path can remove a worktree you did not mean

- Where: removing the checkers' working copies.
- What happened: `git -C platform worktree remove chk1/platform`, run from `work/`, removed `work/chk1/platform`. Git matches a worktree by a unique suffix of its path, so the argument did not have to resolve as a path at all. The match was the intended target, so no harm was done. I used absolute paths for the rest.
- Expected: the brief's "one deletion per call, literal path" rule names absolute paths for git worktree removal too.
- Category: environment
- Project-agnostic? yes
- Follow-up: none needed beyond using absolute paths.
