# Friction log

Append-only. One entry per point where a tool, spec, guide or prompt was wrong,
ambiguous, or missing a step. Feeds M7 (guide improvements, project-agnostic) and
M6 (tool and spec changes).

Entry format:

```
## <YYYY-MM-DD> <short title>
- Where: <tool / spec / guide / prompt, with path and section>
- What happened: <observed, with the evidence path>
- Expected: <what the text or tool promised>
- Category: tool-defect | spec-gap | guide-gap | prompt-gap | environment
- Project-agnostic? yes/no  (no = stays here; yes = candidate for the guide)
- Follow-up: <issue file, commit, or "none yet">
```

## Seeded from the clustering pass (2026-11-25)

## 2026-11-25 Justfile repomix recipes have rotted

- Where: codetracer-specs `Justfile` (`repomix-mcr`, `repomix-codetracer-algorithms`); agent-harbor `Justfile` and `platform/Justfile` patterns
- What happened: `repomix-mcr` globs a directory that now holds about 2.2M tokens; `repomix-codetracer-algorithms` lists `Architecture/RR-Backend-Architecture.md`, which does not exist; some agent-harbor patterns name `*.plan.org` and `.status.md` files that live under `milestones/` and so match nothing. `platform/specs/Review-Methodology.md` still says the billing bundle is 84K tokens; it is about 136K
- Expected: a recipe either produces its bundle or fails loudly
- Category: tool-defect
- Project-agnostic? yes: `ah bundle` already refuses a pattern that matches no file; ad-hoc recipes do not
- Follow-up: none yet. M2 replaces the recipes with `[bundles.*]` declarations

## 2026-11-25 Spec-review finding bounds are sized for small campaigns

- Where: `specs/Fleet-Balance/Issue-Hunting-Campaigns.md`, `fleet.balance.hunt.max-unconfirmed` (default 10)
- What happened: not yet measured. A spec-review campaign over a hundred clusters will hit the bound within the first wave
- Category: spec-gap (to be confirmed)
- Project-agnostic? yes
- Follow-up: measure in M8, see decision D5

## 2026-11-25 A single section can make a topic unreviewable

- Where: agent-harbor `specs/Credentials-Management.md`: 101K of its 141K tokens are the multi-account selection policy
- What happened: the topic `account-selection-policy` is 183K tokens and cannot be split by file
- Category: spec-gap (document too large for one reviewer)
- Project-agnostic? yes: "a spec that does not fit in a reviewable cluster is itself a finding"
- Follow-up: candidate guide item in M7; candidate issue in the owning specs repo

## 2026-11-25 Stale parallel checkouts silently mislead agents

- Where: `~/metacraft` (August copy) versus `~/m/dev`; `~/ah/dev/platform/specs` (July copy) versus the `agent-harbor/platform/specs` submodule; `~/metacraft/metacraft-dev-guidelines` (12 policies) versus `~/ah/dev/metacraft-dev-guidelines` (36)
- What happened: two clustering agents first read the stale copy. Only one noticed
- Category: environment
- Project-agnostic? yes: a bundle should record the commit of each file it packs, so a reviewer's finding names the revision it was made against
- Follow-up: M2 checks whether `ah bundle` records revisions
