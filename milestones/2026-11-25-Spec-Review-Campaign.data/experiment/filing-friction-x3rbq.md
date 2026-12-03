<!-- cspell:disable -->

# Friction notes — batch x3rbq (reprobuild-specs+runquota)

## 2026-11-29 Status vocabulary differs between the guide and the tracker

- Where: guides/Recording-Issues.md §"The `:status:` vocabulary" vs reprobuild-pm `Provisional-Issue-Lifecycle.md` §2 and the operator task (Stage D: "move the record to `open`").
- What happened: the guide's closed vocabulary is `filed|provisional|open|in_progress` in `.org` drawers; the owning tracker (reprobuild-pm) uses Markdown header tables and `provisional → confirmed → in-progress`. The task says to move a comparison-demonstrated record to `open`; the tracker would call it `confirmed` only after an adversarial test.
- Expected: one vocabulary, or a mapping stated in Configuring-Issue-Filing.md.
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: followed the tracker's own format (Markdown, as precedent/filing-report-reprobuild.md did) and used `open` for findings demonstrated by a comparison run, as that precedent did.

## 2026-11-29 The documents reviewed are not the owning specification

- Where: Stage A placement; reprobuild-pm README deviation register row `runquota/issues/`.
- What happened: the cluster bundles are RunQuota's public user docs (`docs/`, `docs/book-isonim/`). The normative behaviour lives in private reprobuild-pm `spec/RunQuota-*.md`, and the release rules in private metacraft-pm `infrastructure/package-distribution.md`. The guide's "specs repo is usually the right home" settles the tracker (reprobuild-pm/issues/), but neither the guide nor the campaign prompt says which spec Stage E should edit when a user doc is the reviewed text and another repository owns the rule.
- Expected: the bundle header (or the campaign table) names the owning spec for each reviewed user doc, so checkers and Stage E start at the rule's owner.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: told checker 1 mid-run to read metacraft-pm's release spec (it was not in its first brief).

## 2026-11-29 "Do not look for a duplicate" hides the strongest defeater

- Where: guides/check.md §"What to do" ("Do not look for a duplicate of this claim in the issue tracker").
- What happened: three of ten findings (F2, F4, F10) are already recorded in reprobuild-pm with earlier checker verdicts, two from rounds of this same campaign earlier today. The checker still spends its budget re-deriving them.
- Expected: the campaign runs the duplicate search before dispatching checkers and does not check a finding that is a duplicate in full; or it hands the checker the existing record as a citation.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: checked all ten anyway (verdicts are evidence for the existing records).

## 2026-11-29 Pickaxe over a blob-less clone is slow

- Where: guides/Recording-Issues.md §"Searching the archive", with the task's `git clone --filter=blob:none`.
- What happened: `git log -S` must fetch every historical blob of `issues/` lazily from the remote; on reprobuild-pm (1100+ issue files) one pickaxe ran past two minutes and went to the background.
- Expected: the guide says that `-S` on a partial clone fetches blobs, and suggests `--diff-filter=D --name-only` (trees only) for the ledger and one batched `git log -S` per term set.
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: none.

## 2026-11-29 A parallel batch filed the same release findings minutes earlier

- Where: Stage A/C duplicate search; metacraft-pm `issues/`.
- What happened: the io-mon batch filed the partial-publication and rebuilt-tag-bytes records at metacraft-pm `bb17ee4` (15:50) after my first search. I had already written a rival record for F3; only a re-search just before committing found the duplicate. The release text is shared by Gosti, io-mon and RunQuota (`gosti-io-mon-runquota-releases.md`), so the three products' `docs/releasing.md` clusters produce the same findings in parallel batches.
- Expected: the campaign groups clusters that review copies of one shared specification into one batch, or names the shared owner so that batches pull and search right before each commit.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: deleted my unpushed draft and added evidence to the existing records instead.

## 2026-11-29 No place for a finding that holds but stays below the bar

- Where: guides/check.md step 4 ("A real error below that bar is a correction to a document, not an issue") vs the task's Stage C ("File what holds").
- What happened: F9 (no Sigstore identity named) holds as written, but the checker judged it below the issue bar because signing is not in use yet. Stage C files only what holds; Stage E edits only what is `open`. A holds-but-below-bar finding has no tracker home and no spec edit.
- Expected: say whether it goes to the ledger, becomes a direct doc correction, or is only reported.
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: reported as a proposed amendment; not filed.

## 2026-11-29 A partial-clone pickaxe failed with exit 119

- Where: guides/Recording-Issues.md §"Searching the archive" on reprobuild-pm (`--filter=blob:none`).
- What happened: `git log -i -S'previous pass' -- issues/` ran in the background for minutes and then failed with exit 119 while lazily fetching blobs. The F6 and F8 archive search therefore rests on the ledger (`--diff-filter=D --name-only`) and on greps of the live files.
- Expected: see the earlier pickaxe note; a full blob fetch (`git fetch --refetch` without a filter) before a pickaxe.
- Category: environment
- Project-agnostic? yes
- Follow-up: neither finding was filed, so no record depends on it.
