<!-- cspell:disable -->

# Friction notes: batch x3ap17 (agent-harbor\_\_platform)

## 2026-11-29 `docs` in candidates.json are relative to the cluster root, not the repository

- Where: candidates.json `file_first[].docs`; task Stage A ("find, for each document named in `file_first`, the repository that owns it").
- What happened: `conductor-design.md`, `brief/preregistration/c9_*.md` and `M9-SEC-Security-Review-Report.md` are named without their directory (`PoC/voice-mode/`, `docs/`). One finding (platform contracts) has an empty `docs` list and names its files only inside its `Location` field. The repository is not named at all; it has to be inferred from the cluster name (`cov-platform-*` vs `cov-agent-harbor-*`) and the bundle provenance header.
- Expected: each candidate carries `repository` and repository-relative paths.
- Category: tool-defect
- Project-agnostic? yes
- Follow-up: make the candidate extractor write repo + full path (it has both in the bundle header).

## 2026-11-29 `--reference` to the local reprobuild clone pool produces broken clones

- Where: Stage A cloning; the pool under ~/.cache/reprobuild/clones/github.com/agent-harbor/ that ahp-b4 used as an alternate.
- What happened: `git clone --reference <pool>/agent-harbor.git` failed with "pack has 31 unresolved deltas"; the platform clone made with `--reference <pool>/platform.git` succeeded but `git log -S -- issues/` then failed with "unable to read 07e4bc6ff…" (the pool is a partial/promisor clone, so it is not a valid reference). Re-cloned platform in full (11 MB) and agent-harbor blobless + sparse; adding the pool only as an extra alternate to the blobless clone worked.
- Expected: the guide says which clone method makes the archive search both complete and fast for a large repository.
- Category: environment
- Project-agnostic? yes
- Follow-up: document "blobless clone + optional pool alternate; never --reference a partial pool" next to "Searching the archive".

## 2026-11-29 The unconfirmed bound is already reached in both trackers before the batch starts

- Where: task Stage C bound ("no more than 10 unconfirmed issues for this project in total").
- What happened: agent-harbor/issues holds 11 provisional records and platform/issues 10 at the heads read. Any finding that cannot be demonstrated by a document comparison can only go to ledger-waiting.json. Same situation as batch ahp-b4 reported.
- Expected: the manager either frees places (a confirmation pass) or says the batch is comparison-only before it starts.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: the campaign manager counts provisional records per tracker before dispatching a batch.

## 2026-11-29 A checker ran `rm` in a combined command

- Where: Stage B checker 2 (sub-agent); the rule "No `rm` inside a combined command".
- What happened: the sub-agent was told not to use `rm` in combined commands. It deleted its own scratch copy of `ah-postgresql.nix` from the session scratchpad with one anyway, and said so. No repository file was touched.
- Expected: checkers follow the deletion rule, or are told to leave scratch files where they are.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: tell the checker in `check.md` "Leave nothing behind" by giving it a scratch directory the campaign cleans up, so it never needs to delete.

## 2026-11-29 Commit hashes written into a record go stale on a rebase before push

- Where: Stage E ("Every spec commit must name its gap record"), platform record for F06.
- What happened: the record's gap section named the spec commit b2e17f8. Three upstream commits landed before the push, and the rebase renamed it c2eb0e3. A follow-up commit (48c7ebd) corrected the record. For agent-harbor I fetched and rebased before writing the hash.
- Expected: the guide says to rebase onto the landing branch before writing a commit hash into a record, or to name the spec commit in a second commit after the push.
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: add that ordering to Stage E of the campaign prompt.

## 2026-11-29 `repro check` is a no-op in the filing clones (again)

- Where: Stage C landing rule "`repro check` as the pre-push gate".
- What happened: in both fresh clones, `repro check --mode pre-push` printed "not a workspace; nothing to enforce … pre-push gate is a no-op". No hook was installed, so nothing ran. All five commits are docs-only (`issues/`, `specs/`, `contracts/`). `--no-verify` was not used. Batch ahp-b4 reported the same.
- Expected: as in ahp-b4.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: as in ahp-b4.

## 2026-11-29 A measured code finding whose only "spec" is a historical summary

- Where: Stage E ("Edit the owning specification").
- What happened: F02's document, root `IMPLEMENTATION_SUMMARY.md`, is a dated "what was implemented" summary, not a spec. The command's spec (`specs/CLI/server.md` § "ah agent follow-cloud-task") is silent on where the adapter code comes from. The ideal design (a build-time path, a path relative to the executable, or a config key) is a design choice I could not settle with confidence, so I made no spec edit and proposed an amendment instead.
- Expected: the prompt says whether a finding against a non-normative document asks for a spec edit in the nearest owning spec, or only for an issue.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: in Stage E, name what counts as the owning specification when the cited file is a report or summary.

## 2026-11-29 Most findings of this batch were about non-normative documents

- Where: candidate selection (`file_first`).
- What happened: 6 of the 10 "best" findings cite dated review reports (`AgentHarborFS-review-0.md`, `M9-SEC-Security-Review-Report.md` twice), implementation summaries, or PoC pre-registrations. In four of them the code or a later decision had already fixed the defect. Precision for this batch is 3/10.
- Expected: the bundle generator marks reports, summaries and PoC files as non-normative, so that the reviewer and the ranker treat them as such.
- Category: tool-defect
- Project-agnostic? yes
- Follow-up: tag clusters such as `docs/*-Report.md`, `*/CodeReview/*`, root `*_SUMMARY.md` and `PoC/**` as non-normative in the bundle header.
