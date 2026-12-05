<!-- cspell:disable -->

# Friction notes, ct-b2 (codetracer-specs, cluster trace-filters-and-recorder-conventions)

## 2026-11-29 The batch names a renamed repository, and one document name exists in two repositories

- Where: campaign brief ("project `codetracer-specs`"), `candidates.json` `docs` (`Trace-Filters.md`), bundle provenance header.
- What happened: `codetracer-specs` is now `codetracer-pm` (`repos/codetracer-pm.toml` `previously`). Findings cite plain `Trace-Filters.md`, and a file of that name exists both at the root of `codetracer-trace-format-spec` (public, canonical) and as `spec/Recording-Backends/Trace-Filters.md` in `codetracer-pm` (private design copy). The `spec/` prefix on the other docs was the only clue, and it was confirmed by the reviewer's section numbers (§§3–6, §10 match the canonical file).
- Expected: `docs` entries carry the repository (for example `codetracer-trace-format-spec:Trace-Filters.md`), and the brief uses the current repository name.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: have the bundle generator write `repo:path` into each finding's `docs`.

## 2026-11-29 check.md is written for one claim; the two-checker cap forces batches

- Where: `guides/check.md` ("You are checking one claim"), brief ("at most two sub-agents").
- What happened: ten findings, two checkers. I wrapped check.md's body in a batch prompt (five claims each, a JSON array of check.md objects with an `id`) and asked for exact quotes in `note`. Both checkers answered in that shape. Neither saw the other's claims or the answers.
- Expected: check.md either supports a batch form or says that a session that may not start one checker per claim may batch them, and how.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: add a "several claims" output variant to check.md.

## 2026-11-29 The brief's "a search settles it, so open" and the guide's "open means an adversarial test failed" disagree for gap findings

- Where: brief stage D; `guides/Provisional-Issues.md` "The lifecycle" (open = "Demonstrated. An adversarial test fails ...") and "This holds claim by claim".
- What happened: three gap findings (trace-filter composition, classifier input, stack projection) state that a document says nothing about X. A grep shows the absence and a quote comparison shows the contradiction. That demonstrates the text defect but not its claimed consequence, such as two recorders disagreeing. I moved them to `open` as the brief says, and each record says which part is measured and which is reasoning. For composition I also ran a scratch test against the shared crate, so that record is measured in the guide's sense too.
- Expected: the guide says whether a documentary gap shown by a search is "measured", and what a record that is part search and part inference is filed as.
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: one sentence in Provisional-Issues.md on documentary findings.

## 2026-11-29 The record format is the tracker's Markdown, so `ah lint` does not apply

- Where: brief stage C ("run `ah lint` on `.org` records"); `guides/Issue-Files.md` (org); both trackers use `issues/*.md` with a `| | |` header table.
- What happened: I followed the trackers' own format, as the precedent reports did, including an earlier record of this same campaign in `codetracer-trace-format-spec`. `ah lint` was not run because there is no `.org` record. `typos` ran clean on all seven files. The repositories' pre-commit sets only refuse added large files and `.ct` recordings, and are not installed in a fresh clone.
- Expected: Issue-Files.md names the Markdown shape these trackers use, or a linter for it.
- Category: guide-gap
- Project-agnostic? no
- Follow-up: none from this session.

## 2026-11-29 A public record of a redaction weakness

- Where: `guides/confirm.md` step 6 ("A test that demonstrates a security weakness never goes to a public repository"); public `codetracer-trace-format-spec/issues/`.
- What happened: the composition record shows that the shared filter crate stops redacting a builtin-redacted `password` when a later filter traces the same scope. The rule covers tests, not records. The behaviour is in public code, and it is triggered by the user's own filter files, not by an attacker. I filed the record publicly, and the probe stayed in a scratch directory. This is a judgement call for the operator.
- Expected: Provisional-Issues.md says whether a record that shows a confidentiality weakness may go in a public tracker.
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: operator decision; the record is `codetracer-trace-format-spec` 90a967a.

## 2026-11-29 A spec copied into a private repository makes "a file in each repository" impossible without breaking the public/private rule

- Where: `metacraft-dev-guidelines/policies/recording-issues.md` "Which repo" ("An issue that spans two repos gets a file in each"); `codetracer-pm/spec/Recording-Backends/Trace-Filters.md`, which the canonical §12 says it mirrors.
- What happened: the three trace-filter defects are in the public canonical text and also in the private design copy. The public records may not cite the private copy. I filed no private record for the copy, to stay inside the bound and avoid a duplicate. Whoever fixes the canonical text has to update the copy too.
- Expected: the copy goes away (DRY), or the policy says how a mirrored private copy is tracked.
- Category: spec-gap
- Project-agnostic? no
- Follow-up: listed in the report as an operator question.

## 2026-11-29 `git log -G` over `issues/` in a blob:none clone of codetracer-pm does not finish

- Where: brief preflight (clone with `--filter=blob:none`); Recording-Issues.md "Searching the archive".
- What happened: `git log --all -G...` and `-S` have to fetch every historical blob of `issues/` (1163 live, 1442 deleted files) and were still running after two minutes, twice. I searched deleted records by filename (`git log --all --diff-filter=D --name-only`) and live records by content instead. Content search of deleted records was therefore not done.
- Expected: the guide says to fetch `issues/` blobs once (for example `git rev-list --all --objects -- issues | git cat-file --batch-check` to prefetch), or recommends a full clone for pm repositories.
- Category: environment
- Project-agnostic? yes
- Follow-up: add a prefetch step to the archive-search instructions.

## 2026-11-29 Operator checkouts were behind the branch tips

- Where: `~/m/codetracer-shell-recorders` (local `agents` at b175e82, `origin/agents` b6d71ca9, about 2000 changed lines in `bash-recorder/`), `~/m/codetracer-js-recorder`, `~/m/codetracer-wasm-*`.
- What happened: the checkers were pointed at those checkouts read-only. My own measurements re-ran from `git archive origin/agents` after a `git fetch` in those checkouts. The fetch only updated remote-tracking refs, and no working tree was touched. The JS measurement used the checkout's built `dist`. Its instrumenter sources are identical at `origin/agents` and `origin/dev`.
- Expected: the brief names which sibling repositories a checker may read, and at which ref.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: none.
