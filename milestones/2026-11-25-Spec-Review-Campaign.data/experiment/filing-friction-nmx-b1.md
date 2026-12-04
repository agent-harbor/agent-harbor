<!-- cspell:disable -->

# Friction notes: nmx-b1

## 2026-11-29 Workspace is at ~/m, not ~/m/dev

- Where: the bundle provenance headers (`repository: ~/m/dev/nixos-modules`, etc.) and the precedent reports.
- What happened: `~/m/dev` does not exist on this host; the workspace (with `repos/*.md` sidecars) is `~/m`.
- Expected: provenance names a path that exists on the host the batch runs on, or names the repository URL.
- Category: environment
- Project-agnostic? yes
- Follow-up: have the bundle generator record the remote URL as well as the local path.

## 2026-11-29 `ah lint` rejects the provisional lifecycle the guides prescribe

- Where: task stage C ("run `ah lint` on `.org` records"); `guides/Provisional-Issues.md` § "Trackers and filing guides with their own shape"; reprobuild-pm `Provisional-Issue-Lifecycle.md`.
- What happened: both trackers keep Markdown records, so the instruction did not strictly apply; run anyway, `ah lint` (installed version) reports `Invalid Status 'provisional'; the closed vocabulary is filed, open, in_progress` and the same for reprobuild-pm's `confirmed`. Existing campaign records in metacraft-pm (`2026-11-28-the-trigger-guard-...md`) fail the same way. It also warns every Markdown record is deprecated.
- Expected: the linter's status vocabulary includes `provisional` (and the per-tracker spellings that the guide says win), or it does not lint trackers that declare their own format.
- Category: tool-defect
- Project-agnostic? yes
- Follow-up: add `provisional` to `ah lint`'s vocabulary; honour a tracker-declared vocabulary.

## 2026-11-29 reprobuild-pm spells "open" as `confirmed`

- Where: task stage D ("move the record to `open`"); reprobuild-pm `Provisional-Issue-Lifecycle.md` §2.
- What happened: reprobuild-pm's lifecycle is `provisional` → `confirmed` → `in-progress`, and `confirmed` is defined by an adversarial test failing on code. A contradiction between two texts confirmed by comparison has no code test; the lifecycle's table offers a gate in `reprobuild-pm/tools/` for "two specs disagree".
- Expected: the task prompt says "the tracker's spelling of open", and says whether a comparison kept in the record counts as confirmation in a tracker whose policy asks for a gate.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: I used `confirmed` and kept the comparison in the record; no gate was added to `tools/` (a lint would be cheap).

## 2026-11-29 Pickaxe search of the archive is impractical in a blob-less clone

- Where: `guides/Recording-Issues.md` § "Searching the archive" (`git log -S`), with the task's `git clone --filter=blob:none`.
- What happened: `git log --all -i -S<term> -- issues` in a blob-less clone fetches every historical blob on demand; in metacraft-pm it did not finish in 300 s for the first term and I stopped it. `git grep` on a blob-less reprobuild clone also stalled. I used the deleted-file ledger (`git log --diff-filter=D --name-only`) plus live greps instead, and the operator's full local checkout for one code search.
- Expected: the guide names the cost, and recommends a full clone (no filter) of the tracker, which is small, with the filter only for large product repositories.
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: amend the guide's Searching the archive section.

## 2026-11-29 A finding whose owner is outside the batch has nowhere to go

- Where: task stage C; `guides/Provisional-Issues.md` § "Keep filing behind confirmation".
- What happened: finding 10 held in part, but the design it concerns (isolation of Agent Harbor task VMs) is owned by Agent Harbor's specifications, which are not in this batch and which the checker could not read. The ledger is defined only for the bound.
- Expected: a rule for findings that hold but whose owning repository is outside the batch (file a stub, defer to the ledger, or report only).
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: I put it in `ledger-waiting.json` with the reason and left the choice to the operator.

## 2026-11-29 Stage E assumes the cited document is a specification

- Where: task stage E; reprobuild-pm `Research/Destructive-Gate-Test-Environments.md`.
- What happened: the confirmed finding is in a research document whose header says "Current-state document. Records ... what we have tried, what we observed". The task asks for an edit that describes "the ideal design only, no history", which conflicts with what this kind of document is for. reprobuild-pm has no `specs/Spec-Writing.md` (spec writing rules were not found under that name).
- Expected: the prompt says what to do when the normative text lives in a research or current-state document: edit only its normative section, move the rule to a spec, or propose only.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: no spec edit made; proposed amendment in the report.
