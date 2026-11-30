<!-- cspell:disable -->

## 2026-11-29 The bound of ten unconfirmed issues is exceeded before the batch starts

- Where: batch brief, stage C ("no more than 10 unconfirmed issues for this project in total"); guides/Provisional-Issues.md § "Keep filing behind confirmation"; guides/campaign.md § 1 step 7.
- What happened: reprobuild-pm/issues/ already holds 190 records whose Status begins `provisional`, 13 of them filed by this campaign's earlier reprobuild-specs batches (rb-b3 4, rb-b4 2, rb-b5 6, rb-cli-surface 1). Read literally, the bound admits no new provisional record. Earlier batches filed anyway, so the bound has been read as per batch.
- Expected: the brief says which population the bound counts (the whole tracker, this campaign, or this batch) and what to do when the pre-existing backlog already exceeds it.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: I applied it literally. A finding that holds and can only be confirmed by running software goes to ledger-waiting.json. A finding demonstrated by a document comparison or a cheap tool probe is filed `open`, which is not unconfirmed. The manager should say whether that is the intended reading.

## 2026-11-29 Two checkers for ten findings cannot each see only one finding

- Where: batch brief, stage B ("at most two sub-agents ... each given only the finding's text ... never ... other findings"); guides/check.md (one claim per check).
- What happened: with ten findings and two sub-agents, each checker has to check five claims in sequence, so by its fifth claim it has seen four other findings. I sent the claims one per message, alternated clusters, and gave related findings (the two §4.6 lock findings, the two workspace-removal findings) to different checkers.
- Expected: either one fresh sub-agent per finding (ten agents in sequence, at most two running at a time), or the brief accepts sequential reuse explicitly.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: say whether "at most two" means two concurrent or two in total.

## 2026-11-29 Half of file_first has empty fields

- Where: candidates.json, file_first entries for cluster rb-test-edges-daemons-and-resources (n=1..5).
- What happened: `fields` is `{}` for all five, so the claim text (Problem, Scenario, Fix) exists only in answers/<cluster>.md. The brief says not to hand the answers to checkers, so I copied each finding's own paragraphs out of the answer myself.
- Expected: the generator fills `fields` for every cluster. The answer format of this cluster uses `**Specific fix.**` where the parser expects `Fix`.
- Category: tool-defect
- Project-agnostic? yes
- Follow-up: fix the candidate extractor's field parser.

## 2026-11-29 The spec-writing guides named by the brief are not where it says

- Where: batch brief, stage E ("read `ah-lib/guides/Spec-Driven-Development.md` and the repository's `specs/Spec-Writing.md` first").
- What happened: there is no `~/m/ah-lib` checkout on this host, and reprobuild-pm has no `specs/` directory and no Spec-Writing document. I used the copy of Spec-Driven-Development.md under guides/, the `Status:` rule in reprobuild-pm/AGENTS.md (spec/Status-Taxonomy-And-Roadmap.md), and the neighbouring "Failed and interrupted fast-forwards" section as the style model.
- Expected: the brief names, for each project, the document that governs its spec writing (for reprobuild-pm probably metacraft-dev-guidelines/policies/documentation-conventions.md).
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: add a per-project spec-conventions path to the batch parameters.

## 2026-11-29 A pickaxe search over issues/ in a blobless clone does not finish

- Where: guides/Recording-Issues.md § "Searching the archive" (`git log -S`), with the brief's `git clone --filter=blob:none`.
- What happened: `git log -i -S<phrase> -- issues/` over 10,922 commits fetched blobs lazily and had not finished its first phrase after more than 5 minutes. I stopped it (it was my own process) and searched the names of deleted records (`git log --diff-filter=D --name-only -- issues/`, 1,839 names, about 2 minutes) plus the open records by grep instead. The search of deleted records' content is therefore incomplete.
- Expected: the guide says that the full-text archive search needs blobs, so either a full (non-filtered) clone of the tracker, or `git rev-list` + a batch `cat-file` over `issues/` only.
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: recommend a non-filtered clone for the tracker (it is small) and blob:none only for product repositories.

## 2026-11-29 A spec-only finding still has to answer "what does the code do"

- Where: batch brief, stage D/E; guides/campaign.md § 3 step 2.5.
- What happened: the ws4 finding (rebase prediction) was measured as a Git fact and filed `open`. Reading reprobuild afterwards showed the code already aborts a rebase that fails after a clean prediction: only the spec text was wrong. The record had to be closed by the spec fix and replaced by a smaller gap record (a discarded abort status and a missing test).
- Expected: before filing `open`, the guide asks the filer to read the code nearest the cited behaviour when the finding is about a product spec. The checker prompt lists that, but the checkers stopped early because code search in a blobless clone was slow.
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: give checkers a full clone, or `git grep` on a local branch with blobs, for the product repository.

## 2026-11-29 An existing tracker record has a spliced line

- Where: reprobuild-pm issues/2026-11-16-the-system-daemon-has-no-specified-service-account-or-endpoint-access.md, § "Expected", last bullet.
- What happened: the bullet reads "system defaults for `--endpoint` and `--state-dir` that match the u## Re-read on 2026-11-17 (at `4609221`)". An earlier edit cut a sentence and joined a heading onto it. I added evidence to the record and did not repair it, because the lost text is not recoverable from the record itself.
- Expected: n/a (a tracker defect, not a guide defect).
- Category: environment
- Project-agnostic? no
- Follow-up: whoever owns that record restores the sentence from `git log -p` of the file.

## 2026-11-29 `ah lint` does not apply to this tracker

- Where: batch brief, stage C ("run `ah lint` on `.org` records").
- What happened: reprobuild-pm records are Markdown (the tracker's own shape, as the precedent report says), so there was no `.org` record to lint. `just lint` needs the dev shell's tools (typos, markdownlint-cli2, lychee are not on PATH). I ran `typos --config typos.toml` on every changed file through `nix shell nixpkgs#typos`. markdownlint and lint-links were not run.
- Expected: the brief names the lint for Markdown trackers.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: none needed beyond naming the per-tracker lint.
