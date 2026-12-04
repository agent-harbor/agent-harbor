<!-- cspell:disable -->

# Friction notes — batch x3ct12 (codetracer-specs)

## 2026-11-29 The project's provisional bound was already reached before this batch began

- Where: batch prompt, Stage C ("no more than 10 unconfirmed issues for this project in total"); guides/Provisional-Issues.md § "Keep filing behind confirmation".
- What happened: at preflight `codetracer-pm` `latest` (5819a68dc) already held 10 records with `Status | provisional`, all filed 2026-11-29 by sibling batches of this same campaign, and `codetracer-trace-format-spec` held 3 more (2026-11-28). The bound was exceeded (13) before this batch filed anything, so every provisional-only finding of this batch can only go to `ledger-waiting.json`.
- Expected: the manager either sizes batches to the free places, or tells each batch how many places it has (and whether the public trace-format-spec tracker counts toward the same project's bound).
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: manager decides whether the bound is per tracker or per project, and allocates places across concurrent batches.

## 2026-11-29 The governing filing policy has no `provisional` status, but sibling records use it

- Where: metacraft-dev-guidelines `policies/recording-issues.md` § "One file per issue" (template `Status | open / in-progress`); guides/Provisional-Issues.md § "Trackers and filing guides with their own shape" ("A filing guide whose status vocabulary is closed and has no such state cannot hold a provisional issue").
- What happened: codetracer-pm follows the Metacraft Markdown policy, whose template lists only `open / in-progress` and does not say whether the vocabulary is closed. The tracker in practice uses `blocked`, `fixed`, `resolved`, `closed`, `decided` and now `provisional` (10 records). I followed the precedent (Markdown header table, `Status | provisional`) for anything provisional.
- Expected: the policy either adopts `provisional` (and `Kind`/`Severity`/`Source` rows and a `## Confirmation` section) or says its vocabulary is closed.
- Category: guide-gap
- Project-agnostic? no
- Follow-up: propose the addition to the owner of `policies/recording-issues.md`.

## 2026-11-29 candidates.json fields are mangled for several findings

- Where: candidates.json `file_first`.
- What happened: `title` is often a fragment of the Fix text (F1, F8, F10 start mid-sentence, e.g. "O, GPU uploads, …" and "\*`glob."), several`fields`carry the next section's heading as content ("### High", "### **HIGH**"), and`docs`gives bare names (`MCR-Stage0-MW88q-Landing.md`) or a file not in the spec repository (`publish-linux.yml`, which lives in runquota).
- Expected: `title` a one-line statement of the defect, `docs` repository-relative paths with the repository named.
- Category: tool-defect
- Project-agnostic? yes
- Follow-up: fix the extraction in the candidate generator.

## 2026-11-29 The archive search is unusable in the `--filter=blob:none` clone the prompt suggests

- Where: batch prompt Stage A ("Clone with FULL history, for example `git clone --filter=blob:none`"); guides/Recording-Issues.md § "Searching the archive" (`git log -i -S'<term>' -- issues/`).
- What happened: in a blob:none clone of codetracer-pm (12,944 commits), the pickaxe fetches every historical blob of `issues/` lazily, one round trip at a time. One term ran for over six minutes without finishing, and Agent Harbor's anti-halt moved the command to the background. I killed it (by PID) and ran the same pickaxe read-only against the operator's full checkout `~/m/codetracer-pm` (`origin/latest` at 5819a68dc, refreshed by a `git fetch` that updated only remote-tracking refs there). It finished in about a minute.
- Expected: the guide should either recommend a full clone (no filter) when the archive search is needed, or say to run `git rev-list --objects` / `git fetch --refetch` for `issues/` first. `--is-shallow-repository` reports `false` for a partial clone, so the guide's check does not catch this.
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: amend the Recording-Issues.md archive section, or the campaign prompt's clone example.

## 2026-11-29 Bare clones made from a partial clone could not read file contents

- Where: my checker setup (`git clone --bare <local partial clone>` and then `remote set-url` to GitHub).
- What happened: the copies lost the promisor configuration, so `git show <branch>:<path>` answered "bad object" for checker A. Checker B found the workaround `git -c remote.origin.promisor=true -c remote.origin.partialclonefilter=blob:none show …`. As a result checker A could not read code and relied on the specs and the Threat Model's citations. I verified the decisive code facts myself afterwards (756dc228, 65c0158bd, 3794d9ff9, the release.yml contents).
- Expected: give each checker a clone made directly from the remote with `--filter=blob:none` (which keeps the promisor), or a full clone.
- Category: environment
- Project-agnostic? yes
- Follow-up: the campaign prompt could include a tested clone recipe for checker working copies.

## 2026-11-29 Most "CRITICAL" findings rest on status narratives that the spec should not carry

- Where: Stage E ("spec behind the code"); spec/Testing/Launcher-Recorder-Compatibility-Tests.md §7, spec/Planned-Features/Native-Target-Recognition.md §8, spec/Testing/Cross-Repo-Test-Catalog.md XRC-NATIVE-06, runbooks/packaging/runquota.md §3.
- What happened: four of the ten findings (F4, F7, F10, and F6 in part) restate a defect that the spec itself narrated as a dated "measured" status block and that had since been fixed in code. The reviewer read the narrative as the current state. The same blocker list was copied in up to four documents and Release-Stabilization.md §6 (a DRY violation). I replaced the copies in the three specs that the findings touched with pointers to the NTR-4 milestone's `:blocked_on:`. I left Release-Stabilization.md §6/RS-1 and Baseline-Assessment-Protocol.md as proposed amendments.
- Expected: the spec-writing guide's "no history" rule makes these status blocks out of bounds, but codetracer-pm's specs carry them widely. A lint for dated status blocks ("measured 2026-…", "RECORDED GAP", "BLOCKED, measured") in `spec/` would prevent the next round of findings.
- Category: spec-gap
- Project-agnostic? no
- Follow-up: the manager decides whether to propose such a lint to the codetracer-pm owner.

## 2026-11-29 "Precision (held divided by checked)" is undefined for "holds in part"

- Where: batch prompt Stage F.
- What happened: no finding held as written; five held in part, after the checker narrowed the severity (all to medium or low) and the scope. The prompt does not say whether "holds in part" counts as held.
- Expected: a definition (for example: held = holds + holds in part, and a separate strict precision).
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: the report gives both numbers.
