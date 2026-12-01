<!-- cspell:disable -->

# Friction notes, batch y4mc5 (metacraft-specs / metacraft-pm, cluster bod-core-design)

## 2026-11-29 The bound of 10 unconfirmed issues "for this project" has no stated scope

- Where: session brief, Stage C ("no more than 10 unconfirmed issues for this project in total"); guides/Provisional-Issues.md § Keep filing behind confirmation.
- What happened: metacraft-pm already holds 26 records with `Status | provisional`, across many areas and repositories, because it is the tracker for every pm-governed repository. Counted over the whole tracker the bound was exceeded before this batch started; counted over the back office it was 5. The sibling batch r3nmx counted by area. I filed nothing provisional (both records were confirmed by comparison and are open), so the question did not decide anything here.
- Expected: the bound names its unit: a tracker, a reviewed repository, or a spec area.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: say in campaign.md which count the bound is held against for a shared pm tracker.

## 2026-11-29 The repository has no specs/Spec-Writing.md

- Where: session brief, Stage E ("read ... the repository's `specs/Spec-Writing.md` first").
- What happened: metacraft-pm has no `specs/` directory and no Spec-Writing file (`git ls-files | grep -i spec-writing` is empty). I followed guides/Spec-Driven-Development.md alone.
- Expected: the brief names the project's own writing guide, or says that the ah-lib guide is the only one.
- Category: prompt-gap
- Project-agnostic? no
- Follow-up: name metacraft-dev-guidelines' documentation conventions in the brief for metacraft projects, if that is the intended guide.

## 2026-11-29 One commit per finding when two findings change the same file needs partial staging

- Where: session brief, Stage E ("One commit per finding, path-limited", "`git commit --only -- <paths>`").
- What happened: findings 1 and 7 both corrected `metacraft-staff-back-office.md`. `git commit --only -- <path>` commits the whole working-tree file, and `git add -p` is interactive. I split the diff into hunk files and staged the first with `git apply --cached`, committed it with a plain `git commit` (the index held nothing else, checked with `git diff --cached --stat`), then committed the second with `--only`.
- Expected: the rule says how to make two path-limited commits to one file, or allows editing and committing one finding at a time.
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: write the edit, commit, edit, commit order into the brief.

## 2026-11-29 A rebase before the push changes the hashes that records already cite

- Where: Stage C/E landing on `latest`; the record cited the spec commit's hash.
- What happened: `latest` moved by ten commits while I worked. I rebased my six unpublished commits to fast-forward, and the hash that the Stripe record cited for its spec fix changed. One more commit corrected it.
- Expected: cite a hash in a record only after the commit is pushed, or fetch and rebase before writing cross-references.
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: add "fetch and rebase before citing your own hashes" to the landing step.

## 2026-11-29 A checker's correction surfaced a second contradiction the finding did not state

- Where: guides/check.md (corrections), guides/Provisional-Issues.md § Check it before you file it, step 5.
- What happened: for finding 1 the checker corrected the claim. Connect transfers belong to the payout executor's rail credential, not to billing. That correction is itself a contradiction with D6 ("the only one that changes anything there"). I filed it in the same record, since both halves are about who holds a Stripe credential, after reading the quotes myself. No second independent reader checked that half.
- Expected: the guide says whether a contradiction found through a checker's correction needs its own independent check before it is filed.
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: decide whether the filer's own re-read of the quotes is enough for a contradiction shown by grep.

## 2026-11-29 zsh expands `$r:s...` in `git show "$r:path"`

- Where: shell commands of this session (zsh is the login shell).
- What happened: `git show "$r:specs/..."` failed with "bad substitution", because zsh reads `:s` as a history modifier. `${r}:specs/...` works.
- Expected: nothing in the guides. This note is for prompt authors who write loops over refs.
- Category: environment
- Project-agnostic? yes
- Follow-up: none.
