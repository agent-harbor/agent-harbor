<!-- cspell:disable -->

## 2026-11-29 The campaign says "open"; the tracker's lifecycle says "confirmed" and does not cover a comparison

- Where: task brief stage D; reprobuild-pm `Provisional-Issue-Lifecycle.md` §2; guides/Provisional-Issues.md "The lifecycle".
- What happened: the brief moves a comparison-demonstrated record to `open`. reprobuild-pm's own lifecycle names the next state `confirmed` and defines it as "an adversarial test fails on the current code". A grep over documents is neither. I followed the tracker's own precedent (rb-b5's record, "open — demonstrated by the comparison below … the behaviour itself is not yet demonstrated by a test").
- Expected: one spelling, and a rule saying which state a record demonstrated by a comparison over the documents (not by a test of the code) takes in a tracker whose lifecycle says `confirmed`.
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: add a "demonstrated by comparison" row to the lifecycle table of both guides.

## 2026-11-29 Archive search in a blobless clone: `git log -S` fetches blobs one by one

- Where: guides/Provisional-Issues.md "Check that the archive is there"; Recording-Issues "Searching the archive".
- What happened: the brief requires `--filter=blob:none`. `git log --all -S<term> -- issues/` over 10,997 commits of reprobuild-pm lazily fetched each blob and had not printed its first result after 4 minutes; I killed it (my PIDs). I searched the names of deleted records instead (`git log --diff-filter=D --name-only`, trees only, 1,894 deletions), plus a content grep of the open records. The contents of deleted records were not searched.
- Expected: the guide should say how to search the archive in a partial clone (for example `git rev-list --objects --all -- issues/` plus one batched `git fetch` of the missing blobs, or a full clone of only the tracker).
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: document the batched-fetch recipe or allow a full clone of the tracker repository.

## 2026-11-29 A local clone of a blobless clone fails

- Where: brief stage B, "each in its OWN working copy".
- What happened: `git clone <local blobless clone>` and a later `git fetch` from it failed with "lazy fetching disabled … could not fetch … from promisor remote". I cloned the two public product repositories again from GitHub for each checker and gave each a sparse `git worktree` of reprobuild-pm (spec/, milestones/, Measurements/; no issues/).
- Expected: the guide could name the working recipe for checker copies (fresh clones, or worktrees of the one partial clone).
- Category: environment
- Project-agnostic? yes
- Follow-up: none needed beyond a sentence in campaign.md.

## 2026-11-29 candidates.json truncates a title that contains "/"

- Where: candidates.json, `file_first` n=9.
- What happened: `title` is "overlap discipline."; the heading reads "Bounded admission depends on an unenforced release/overlap discipline." The extractor seems to split the heading on " / " or "/" and take the last part.
- Expected: the full title.
- Category: tool-defect
- Project-agnostic? yes
- Follow-up: split the heading on " / " only once, from the left after the document part, or carry the title as a separate field.

## 2026-11-29 A bare `verification/README.md` in `docs` is ambiguous between two repositories

- Where: candidates.json n=4, 5 and 10.
- What happened: the cluster spans nim-shm-gset and nim-shm-lease, both with a `verification/README.md`. Findings 4 and 5 meant the lease one and 10 the gset one; I inferred this from the paired document and told the checkers so.
- Expected: docs paths qualified by repository.
- Category: tool-defect
- Project-agnostic? yes
- Follow-up: make the bundle generator emit repo-qualified paths.

## 2026-11-29 Two checkers and ten findings: check.md assumes one claim per checker

- Where: guides/check.md; brief "at most two sub-agents".
- What happened: with a cap of two checkers I gave each one five claims in one prompt, asked for a JSON array, and changed the 30-tool-call bound to apply per claim. Both returned well-formed answers (23 and 26 tool calls in total).
- Expected: check.md could define the multi-claim form (array output, per-claim independence, budget per claim).
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: add a `{{CLAIMS}}` variant to check.md.

## 2026-11-29 Is a numbered "normative requirement" (SM-4) an authoritative requirement?

- Where: Spec-Driven-Development.md "Authoritative Requirements vs. Design" rule 6; reprobuild-pm `spec/RunQuota-Shared-Memory-Transport.md` §"Invariants (SM-\*)".
- What happened: the fix for F9 is either to qualify SM-4 or to enforce it in code. SM-\* are "the transport's normative requirements" but carry no `-AREQ` id, so the guide does not say whether an agent may narrow one. I did not touch SM-4. I stated the assumption beside the proof in Structures, which is true under either choice, and recorded the choice as "Decision needed".
- Expected: the guide should say how to treat legacy requirement lists that predate the AREQ convention (treat them as areqs until the owner says otherwise).
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: one sentence in Spec-Driven-Development.md rule 6.

## 2026-11-29 `ah lint` does not apply to this tracker, and its own lints are not installed

- Where: brief stage C ("run `ah lint` on `.org` records").
- What happened: reprobuild-pm records are Markdown, so `ah lint` does not apply. `just lint-md`/`lint-spelling` need `markdownlint-cli2` and `typos`, which are not on PATH. I ran both through `nix shell nixpkgs#markdownlint-cli2 nixpkgs#typos` on the changed files only: no findings in them. The repository-wide run shows pre-existing errors in other files. `lint-links` (lychee) was not run; I checked every relative link in my records with a shell loop.
- Expected: the brief could name the tracker's own lint for Markdown trackers.
- Category: environment
- Project-agnostic? no
- Follow-up: none.
