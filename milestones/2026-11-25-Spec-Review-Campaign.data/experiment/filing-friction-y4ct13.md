<!-- cspell:disable -->

# Friction notes, batch y4ct13 (codetracer-specs)

## 2026-11-29 candidates.json carries no severity and no document list

- Where: `candidates.json`, every `file_first` entry.
- What happened: `severity` is `UNKNOWN` and `docs` is `[]` for all ten; the severity (CRITICAL/HIGH/MEDIUM) and the location survive only as the first word and the `**Location:**` line of `fields.Text`.
- Expected: the extractor fills `severity` and `docs` from the answer, as the task text ("CRITICAL then HIGH then MEDIUM", "each document named in `file_first`") assumes.
- Category: tool-defect
- Project-agnostic? yes
- Follow-up: parse `**Location:**` and the leading severity word in the candidate extractor.

## 2026-11-29 The project name in the batch is a repository's old name

- Where: task text ("project `codetracer-specs`"), bundle provenance (`m_dev_codetracer-specs_origin.git`, a macOS path).
- What happened: `codetracer-specs` was renamed `codetracer-pm` on 2026-10-02 (`~/m/repos/codetracer-pm.toml`, `previously = codetracer-specs`). Nothing in the batch says so; there is no `~/m/codetracer-specs` on this host.
- Expected: the batch names the current repository and its URL.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: resolve `previously` renames when the manager writes the batch.

## 2026-11-29 The provisional bound was already full before this batch started

- Where: task Stage C ("no more than 10 unconfirmed issues for this project in total"); `Provisional-Issues.md` § "Keep filing behind confirmation".
- What happened: at `codetracer-pm` `latest` 0d15a86e there were already 10 records with `Status | provisional`, all from other spec-review batches of 2026-11-28/29 running concurrently. Every finding of this batch that holds but cannot be confirmed by a comparison therefore goes to the ledger. Concurrent sessions can each count 9 and each file one, overshooting the bound.
- Expected: the manager hands each batch its share of the bound, or the guide says how concurrent sessions reserve places.
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: allocate the bound per batch in the manager.

## 2026-11-29 check.md's output has no field for the quoted text

- Where: `guides/check.md` § "Required output"; task Stage B ("quotes the text word for word with document and section").
- What happened: `quotes[]` carries only `citation`, `found`, `note`; the text itself has no field. I asked the checkers for an extra `verbatim_quotes` list.
- Expected: one schema that matches what the campaign asks of a checker.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: add `text`, `document`, `section` to `quotes[]` in check.md.

## 2026-11-29 "At most two sub-agents" versus "each given only the finding's text"

- Where: task Stage B and Rules ("Cap sub-agent forks at two").
- What happened: two agents cannot each check five findings without seeing other findings, which the task forbids. I read the cap as two at a time, and started a fresh checker per finding, two concurrently (ten in all).
- Expected: the task says whether the cap is concurrent or total.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: state "two concurrently, one finding per checker".

## 2026-11-29 The pickaxe search is very slow in a blob-less clone

- Where: `Recording-Issues.md` § "Searching the archive"; task Stage A (`git clone --filter=blob:none`).
- What happened: `git log -S` over `issues/` in a `--filter=blob:none` clone of codetracer-pm (1398 issue files, long history) fetches each blob lazily and ran past two minutes per term.
- Expected: the guide notes that `-S` in a partial clone needs the blobs of `issues/` first (for example `git rev-list --objects --all -- issues/ | git cat-file --batch-check` style prefetch, or a full clone of a spec repository, which is small).
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: recommend a full (non-partial) clone for issue trackers.

## 2026-11-29 The repository has no specs/Spec-Writing.md

- Where: task Stage E ("the repository's `specs/Spec-Writing.md`").
- What happened: codetracer-pm keeps specifications under `spec/` and has no `Spec-Writing.md`; its conventions are `spec/Documentation-Conventions.md`. The ah-lib guide exists at `~/m/agent-harbor/ah-lib/guides/Spec-Driven-Development.md` (and `~/m/agent-harbor/specs/Spec-Writing.md` for agent-harbor itself).
- Expected: the task names the per-project conventions document or says to look for it.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: none needed beyond naming the fallback.

## 2026-11-29 A confirmed contradiction that the order of authority settles is filed and closed in the same session

- Where: task Stages D/E; `Provisional-Issues.md` § "Findings with no behaviour behind them" ("Close it with the decision").
- What happened: finding 10 was demonstrated by a comparison and filed `open` (faa8f026); §5.3's rules are a recorded user decision and a standing requirement, so no owner decision was needed, and the spec fix (c6a1135e) deleted the record two commits later. The remaining code work already had a home in NTR-3, which the fix commit extended. The record therefore lives only in history.
- Expected: the task says whether such a record is kept open until the code follows, or closed with the spec edit once a plan owns the code work. I closed it, following the guide.
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: say in Stage E which of the two applies.

## 2026-11-29 Several checks found the plan ahead of the spec

- Where: findings 4, 6, 9 (Noir Studio).
- What happened: the milestones file states rules the spec lacks (NS2's generation-stamped lock, NS8a's per-write authorization, NS9a's "the bytes the wallet signs equal the bytes shown"), in deliverables and test descriptions. A reviewer reading only `spec/` reports them as gaps. This is the "milestones do not define the product" rule of Spec-Driven-Development.md being broken, and it inflates spec-review findings.
- Expected: bundles for a Planned-Features spec include its milestones file, or the finder is told that plans may carry normative text.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: add the owning `.milestones.org` to coverage bundles.
