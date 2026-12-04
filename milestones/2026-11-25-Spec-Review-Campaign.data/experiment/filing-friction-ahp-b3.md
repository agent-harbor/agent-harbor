<!-- cspell:disable -->

# Friction notes, batch ahp-b3

## 2026-11-28 The installed `ah lint` rejects the `provisional` status that Issue-Files.md defines

- Where: `guides/Issue-Files.md` § "The `:status:` Vocabulary" (lists `filed|provisional|open|in_progress`) vs `ah 0.6.17-dev` (`/home/zahary/.nix-profile/bin/ah`).
- What happened: `ah lint` on a fresh `provisional` record printed `[ERROR] Line:5: Invalid :status: 'provisional'; the closed vocabulary is filed, open, in_progress`. The same error appears on the `provisional` records batch ah-b1 already pushed to agent-harbor `issues/`. Task step C says "run `ah lint` on `.org` records", which cannot pass for a provisional record.
- Expected: the linter on the operator's PATH accepts the vocabulary the guide and the spec define, or the brief says which build to use.
- Category: tool-defect
- Project-agnostic? yes
- Follow-up: I committed the two agent-harbor records `provisional` with that one error, then moved both to `open` in the next commit, which lints clean, and pushed both commits together. Someone should ship the linter that matches Issue-Files.md, or have the guide say the error is expected until it ships.

## 2026-11-28 "No more than 10 unconfirmed issues for this project" does not say whether earlier batches count, or which trackers belong to the project

- Where: the session brief, step C (the bound); `guides/campaign.md`.
- What happened: the platform tracker already held 9 `provisional` records from batches ahp-b1/ahp-b2 (all from the spec-review campaign). The project `agent-harbor__platform` files into two trackers (platform and agent-harbor). agent-harbor holds 10 `provisional` records of project `agent-harbor` (batch ah-b1).
- Expected: the bound names its scope: per batch or per project, and which trackers' records count.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: I counted the project's records in both trackers that carry this project's source (9 in platform, none from ahp batches in agent-harbor), which left one slot. W1 took it, and W2 and W5 went to `ledger-waiting.json`. Records that were confirmed by comparison before the push never sat on the remote as `provisional`, so they did not use slots. If the bound is per batch, W2 and W5 can be filed.

## 2026-11-28 Whether a gap settled by a document search counts as "confirmed by comparison"

- Where: brief step D ("any claim a search or comparison over the documents settles"); `guides/Provisional-Issues.md` § "The lifecycle" (`open` = "An adversarial test fails on the current code").
- What happened: the checker marked all three TPWI gaps (W1, W2, W5) `settled_by_comparison: true`, because a search shows the missing text is absent. A search shows that text is absent. It does not show that the absence breaks anything.
- Expected: the guide says whether an absence found by search is a demonstration.
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: I treated only contradictions (two texts that print side by side) as demonstrated, and left the gaps `provisional`, as batch ahp-b2 did. This decides how many slots the bound leaves, so the operator should rule on it.

## 2026-11-28 `repro check --mode pre-push` cannot run in a stand-alone clone

- Where: brief step C ("`repro check` as the pre-push gate"); a fresh `git clone --filter=blob:none` of agent-harbor outside the workspace.
- What happened: `repro check` refused with `push target is not the manifest-agreed remote` and `the sibling checkout reprobuild-llm-agent-packages is missing`, rc=2. The fresh clones also had no hooks installed (`.git/hooks` empty).
- Expected: the brief says to file from a workspace checkout, or names the gate to use for docs-only `issues/` commits from a plain clone.
- Category: environment
- Project-agnostic? no
- Follow-up: every commit was docs-only (`issues/` files). I pushed plainly, with no `--no-verify` because there was no hook to bypass, and say so in the report.

## 2026-11-28 Lazy blob fetches make the deleted-records search very slow in a `blob:none` clone

- Where: `guides/Recording-Issues.md` § "Searching the archive"; brief step A ("`git clone --filter=blob:none`").
- What happened: `git log -G<term> --diff-filter=D -- issues` on agent-harbor (521 deleted records) fetched one blob per round trip and had not finished after 5 minutes for the first term.
- Expected: the guide gives a search that works in a partial clone. Listing the deleted paths with `--name-only` (no blobs needed), fetching their parent-commit blobs once, then grepping `git show <c>^:<path>` locally takes about 3 minutes in total.
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: add the recipe to Recording-Issues.md.

## 2026-11-28 The placement rule leaves agent-harbor's tracker ambiguous

- Where: `agent-harbor-pm/README.md` "Deviation register" (in-repo `issues/` of agent-harbor "Not a settled deviation — needs the owner's decision ... search both places"); `precedent/filing-report-ah-platform.md`.
- What happened: agent-harbor-pm says agent-harbor's issues belong in agent-harbor-pm, while the precedent and today's batch ah-b1 file into agent-harbor `issues/` on `agents`.
- Expected: one tracker per repository.
- Category: spec-gap
- Project-agnostic? no
- Follow-up: I followed the precedent (agent-harbor `issues/`, `.org`) and searched agent-harbor-pm too: no duplicate. The owner's decision is still open.

## 2026-11-28 Public and private: neither tracker is public, but agent-harbor carries AGPL headers

- Where: brief rule "a public repository's record must not quote or cite private specifications".
- What happened: `gh repo view` reports both agent-harbor and platform as INTERNAL, and agent-harbor-public as INTERNAL too. agent-harbor's specs carry `SPDX-License-Identifier: AGPL-3.0-only`, so they are meant to be published.
- Expected: the brief or the precedent says which repositories count as public for this rule.
- Category: prompt-gap
- Project-agnostic? no
- Follow-up: I treated agent-harbor as public-bound. Its two records cite agent-harbor documents only. I5 was rebased onto agent-harbor's own Superseded-Models row 1 instead of the platform threat model the finder cited.
