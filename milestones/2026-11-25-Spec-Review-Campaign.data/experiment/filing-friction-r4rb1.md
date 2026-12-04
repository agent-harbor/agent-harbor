<!-- cspell:disable -->

# Friction notes, batch r4rb1

## 2026-11-29 SSH clone of the tracker fails on this host; HTTPS works

- Where: Stage A preflight, `git clone git@github.com:metacraft-labs/reprobuild-pm.git`.
- What happened: the SSH clone failed with "Please make sure you have the correct access rights", while `gh repo view` reported viewer ADMIN and the HTTPS clone (through the `gh` credential helper) succeeded and later pushed.
- Expected: the prompt or the precedent names the remote form that works on the filing host.
- Category: environment
- Project-agnostic? yes
- Follow-up: none; HTTPS used throughout.

## 2026-11-29 The repository has no `specs/Spec-Writing.md`

- Where: task prompt Stage E ("read ... the repository's `specs/Spec-Writing.md` first").
- What happened: `reprobuild-pm` keeps its specifications in `spec/` and has no `Spec-Writing.md` (`find . -name Spec-Writing.md` is empty). Batch r2rb-b13 reported the same. I used `guides/Spec-Driven-Development.md`, `spec/Status-Taxonomy-And-Roadmap.md` and the repository's `AGENTS.md`.
- Expected: the prompt names the spec-writing guide per project, or says what to use when none exists.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: manager.

## 2026-11-29 The bound on unconfirmed issues still has no counting rule

- Where: task prompt Stage C ("no more than 10 unconfirmed issues for this project in total").
- What happened: `reprobuild-pm/issues/` holds 220 records whose Status row begins `provisional`, 40 of them filed today. Read literally, nothing may be filed. Earlier batches (r2rb-b1, r2rb-b13) counted only their own new records; I did the same.
- Expected: the bound says whether it counts this batch, the campaign, or the tracker.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: manager.

## 2026-11-29 `git log --diff-filter=D` over `issues/` in a blob:none clone takes minutes

- Where: Stage A, the resolved-issue search of `Recording-Issues.md` § "Searching the archive".
- What happened: the deletion ledger over 11,143 commits took over two minutes and moved to the background; a pickaxe (`-S`) would fetch every blob of `issues/` history and was not attempted. I searched deleted record names and read the candidate deleted records with `git show <sha>^:path`.
- Expected: the guide notes that in a partial clone the pickaxe is expensive and the name ledger plus `git show` is the practical first pass.
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: none.

## 2026-11-29 "Reviewer miss" versus "spec lags" when the spec states the rule and an older sentence contradicts it

- Where: task prompt Stage E (the two `already specified` sub-verdicts).
- What happened: for F3 the checker answered `already specified: reviewer miss`. The per-user section states the limitation, but the preamble still said every host has exactly one coordinator. That sentence was superseded by the 2026-11-05 decision. I recorded `spec lags code` and corrected the preamble. F4 has the same shape: a superseded §4.2 table sits under a banner that marks it superseded. I left that as a proposed amendment, because the whole §3–§4 is declared pre-decision narrative and editing one table would leave the rest half-updated.
- Expected: the prompt says which sub-verdict applies when the right rule is stated and a superseded sentence elsewhere in the same document contradicts it.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: manager.

## 2026-11-29 A measured decision without the destructive step: `confirmed` or `provisional`?

- Where: `Provisional-Issues.md` § "Check it before you file it" step 1, against the tracker's `Provisional-Issue-Lifecycle.md` (`confirmed` = an adversarial test in the owning repository).
- What happened: for F2 the installed `repro` showed the reaper's decision (`olDead`, `rdOrphaned`, 7 s into an 1,800 s hold). The destroy itself needs a cloud account and was not run. Following the precedent of batch rbx-b5 ("confirmed (measured)"), I filed it `confirmed`, said what was not run, and gave the regression test's plan.
- Expected: the guide says whether a measurement of the decision, short of the harmful act, confirms a finding.
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: none.
