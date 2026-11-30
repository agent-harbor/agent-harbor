<!-- cspell:disable -->

# Spec lint report: deterministic checks over the tier A and B clusters

> **Status of everything below: CANDIDATE findings of a deterministic check.** Nothing in this report has been filed as an issue, anywhere. No finding has been demonstrated; a program matched a pattern and a person (here: the author of the checker) read a sample. The next step is the manager's, and it is described under "What the guide would do next".

Files in this change set (all under `milestones/2026-11-25-Spec-Review-Campaign.data/`): `tools/spec_lint.py`, `tools/test_spec_lint.py`, `experiment/spec-lint-report.md` (this file), `experiment/spec-lint-findings.json`.

## What was run

- Input: `master-table.json`, tier A and B clusters: 75 clusters, 1025 file entries, 1012 distinct files (a file can belong to several clusters and is linted once, its findings carry all its clusters). 1008 files were linted; 4 were skipped because they are not `.md`/`.org` (3 `.json`, 1 `.tla`).
- Files were read from the source checkouts named in the table (`~/m/dev/...`, `~/ah/dev/...`) read-only. The only other access to those checkouts is `git log -1 --format=%cs -- <file>` for check 9. No fetch, checkout or write.
- Command: `python3 -I tools/spec_lint.py run --master master-table.json --json experiment/spec-lint-findings.json` (about 11 s). Tests: `python3 -I tools/test_spec_lint.py` runs 57 tests on fixture trees in a temp directory (justified in the test file header: the real inputs are 1000+ files in about 35 moving checkouts). All 57 passed on the final tree.
- Checks are documented in the module docstring of `spec_lint.py`. Two deviations from the brief, both deliberate: (a) `link-file` is split in two, `link-file` (target inside the checkout, HIGH) and `link-file-external` (target resolves outside the checkout, e.g. `../codetracer-specs/x.md`, MEDIUM) because whether a sibling repo is cloned beside the checkout is a property of the machine, not of the spec; (b) backticked-path findings (`path-ref`) are MEDIUM, not HIGH, because the brief reserves HIGH for links and section references and a backticked path is a prose citation that often legitimately points into another repository.
- Check 10 (markers) is a count, not a finding: `TBD` 98, `TODO` 38, `FIXME` 0, `XXX` 0 in prose outside fenced code (JSON key `markers`).
- `fence` (check 3) found nothing in these files: no unbalanced Markdown fence or Org `#+begin` block. The check is tested; zero is a result, not a gap.

## Totals per check (final checker)

| Check                | Severity                     | Findings | Distinct files | Precision in hand-checked samples |
| -------------------- | ---------------------------- | -------: | -------------: | --------------------------------- |
| `link-file`          | HIGH                         |       33 |             14 | 5/5 TP, 0 FP, 0 unclear           |
| `link-file-external` | MEDIUM                       |       96 |             33 | 2/5 TP, 0 FP, 3 unclear           |
| `section-ref`        | HIGH                         |       79 |             18 | 1/20 TP, 12 FP, 7 unclear         |
| `link-anchor`        | MEDIUM                       |       25 |             21 | 4/5 TP, 1 FP, 0 unclear           |
| `dup-heading-target` | MEDIUM                       |        3 |              2 | 3/3 TP, 0 FP, 0 unclear           |
| `table`              | MEDIUM                       |       21 |              9 | 4/4 TP, 0 FP, 0 unclear           |
| `fence`              | MEDIUM                       |        0 |              0 | n/a (0 findings)                  |
| `org-drawer`         | MEDIUM                       |       37 |              6 | 5/5 TP, 0 FP, 0 unclear           |
| `path-ref`           | MEDIUM                       |      452 |            160 | 2/20 TP, 16 FP, 2 unclear         |
| `front-matter-date`  | LOW                          |       29 |             29 | 4/5 TP, 0 FP, 1 unclear           |
| **all**              | HIGH 112, MEDIUM 634, LOW 29 |  **775** |            242 |                                   |

Precision counts pool the three samples below. Findings the checker no longer reports after a fix are still counted in the pool (they were verdicts on what the checker said then), so the pooled `link-anchor`, `path-ref` and `section-ref` figures are pessimistic for the final checker; the per-sample tables say which items were fixed.

## Before and after counts (checker calibration)

All 75 clusters re-run after each step. Steps 1 to 2 were done on distributions only (first look at the output, before any sampling); step 3 onwards followed hand-verified samples.

| Step | What changed                                                                                                                                                                                                    | Total | path-ref | section-ref |       link-file | link-file-external | link-anchor | table | org-drawer | front-matter | dup-heading |
| ---- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ----: | -------: | ----------: | --------------: | -----------------: | ----------: | ----: | ---------: | -----------: | ----------: |
| 0    | first run                                                                                                                                                                                                       |  3141 |     2401 |         440 | 130 (not split) |                  - |          80 |    21 |         37 |           29 |           3 |
| 1    | path-ref needs an existing first directory; section-ref skips refs beyond the last top-level section and refs qualified in the sentence; link-file split in two                                                 |  1537 |      968 |         269 |              34 |                 96 |          80 |    21 |         37 |           29 |           3 |
| 2    | `{#custom-id}` heading ids accepted; bare doc names found in another campaign checkout accepted; `~/` links skipped                                                                                             |  1106 |      591 |         269 |              33 |                 96 |          27 |    21 |         37 |           29 |           3 |
| 3    | (after sample 1) HTML tags inside code spans kept in slugs; path-ref needs the parent directory to exist and skips dot-dir paths; section-ref needs the document to resolve at least 3 and half of its own refs |   871 |      541 |          86 |              33 |                 96 |          25 |    21 |         37 |           29 |           3 |
| 4    | host names and extension fragments (`.milestones.org`, `cache.nixos.org`) skipped                                                                                                                               |   796 |      466 |          86 |              33 |                 96 |          25 |    21 |         37 |           29 |           3 |
| 5    | (after samples 2 and 3) illustrative names (`foo`), `of that spec`, capitalised word before a section reference, other named reference in the sentence                                                          |   772 |      452 |          76 |              33 |                 96 |          25 |    21 |         37 |           29 |           3 |
| 6    | bold numbered paragraphs (`- **8.4 Resume ...**`) count as sections (final)                                                                                                                                     |   775 |      452 |          79 |              33 |                 96 |          25 |    21 |         37 |           29 |           3 |

## Verdict: which checks are usable

Usable as filing candidates (a person still reads each one): `link-file`, `link-anchor`, `dup-heading-target`, `table`, `org-drawer`. In the samples every item was a real mismatch between what the text says and what the file system or the Markdown/Org grammar gives, with one exception per check class that was fixed in the checker.

- `link-file` (33): 5 of 5 sampled were real broken links (wrong depth of `../`, moved or never existing files). Cleanest check.
- `link-anchor` (25): 4 of 5 real; the one false positive was a slug bug (HTML-like text inside a code span in a heading) and is fixed. Real causes: anchors written as prefixes of headings that carry a suffix, or headings that were renamed.
- `dup-heading-target` (3): 3 of 3 real, but only 3 exist.
- `table` (21): 4 of 4 real. Many come from `|` inside code spans, which GFM splits as cell separators unless escaped. That is GitHub behaviour, but other renderers may differ.
- `org-drawer` (37): 5 of 5 mechanically correct, with a caveat. One is a genuinely unclosed drawer. The other four are drawers under indented `** Heading` lines (or under a heading that wraps onto a second line): Org does not read those as headings, so the drawer is not a property drawer. Whether the authors rely on a tool that is more lenient than Org is unknown, so treat as "style/portability", not as an Org-spec violation by intent.

Usable with a caveat:

- `link-file-external` (96): not wrong, but undecidable from the checkout. In the sample 2 of 5 were real (the sibling repo exists and the stated path is wrong), 3 of 5 depend on which sibling repos are cloned. No false positives, no way to tell which are true without the workspace layout. Use only with the sibling repos present.
- `front-matter-date` (29): 4 of 5 sampled match the definition (Draft status, `last_updated` more than 30 days before the last commit), but the last commit is sometimes a bulk link repair or CLI consolidation, which says little about whether the content date is wrong. Low value; LOW severity is right.

Too noisy to use as they stand (precision under 15% in the samples):

- `path-ref` (452): pooled 2/20 TP, 16 FP, 2 unclear. Specs cite implementation files of other repositories, runtime locations, third-party paths, planned files and illustrative names in backticks; a file-existence test cannot tell these from a stale citation. Even after four rounds of guards (parent directory must exist, dot-dirs and host names skipped, illustrative names skipped) the sample of the final-ish checker was 1 of 8 real. The real ones were same-repo paths in an existing directory (`crates/.../acp_types.rs`). A usable variant would have to be restricted to paths whose first segment is a directory of the same checkout AND whose file lived there in an earlier commit (git history), which this tool does not do.
- `section-ref` (79): pooled 1/20 TP, 12 FP, 7 unclear. Specs cite `§n` of other documents without naming them in the sentence, and number paragraphs in ways headings do not show. The guards removed about 80% of the first run (440 to 79) but 1 of 8 in the last sample was real (a dangling `§6.6` after section 6.5 was dropped). HIGH severity is not warranted for this check; it should be treated as LOW until a reference is also resolved against the documents it names.

## Per cluster: top 3 checks

"Usable" is the count of `link-file`, `link-anchor`, `dup-heading-target`, `table`, `org-drawer` and `front-matter-date` findings; the noisy checks (`path-ref`, `section-ref`, `link-file-external`) are in the totals but are what the top 3 is mostly made of.

| Cluster                                        | Total | Usable | Top 3 checks (count)                                          |
| ---------------------------------------------- | ----: | -----: | ------------------------------------------------------------- |
| rb-test-edges-daemons-and-resources            |    32 |     22 | `org-drawer` 22, `link-file-external` 5, `path-ref` 5         |
| reprobuild-user-guide-and-agent-docs           |    35 |     18 | `path-ref` 17, `link-anchor` 10, `link-file` 8                |
| platform-billing-commercial                    |    12 |     10 | `link-file` 9, `front-matter-date` 1, `link-file-external` 1  |
| bod-core-design                                |    10 |     10 | `table` 10                                                    |
| rb-store-and-local-caching                     |    14 |      9 | `org-drawer` 9, `path-ref` 3, `section-ref` 2                 |
| llm-request-capture-active-proxy               |    10 |      7 | `front-matter-date` 4, `link-anchor` 3, `path-ref` 3          |
| codetracer-recorders-ctfs-audits               |    55 |      5 | `path-ref` 32, `link-file-external` 18, `table` 5             |
| long-horizon-and-task-orchestration            |    14 |      5 | `path-ref` 9, `front-matter-date` 2, `link-anchor` 2          |
| session-core                                   |     7 |      5 | `front-matter-date` 3, `link-anchor` 2, `path-ref` 2          |
| trace-filters-and-recorder-conventions         |    92 |      4 | `path-ref` 84, `link-file-external` 4, `org-drawer` 4         |
| rb-foundations-and-invariants                  |    17 |      4 | `link-file-external` 12, `link-file` 4, `path-ref` 1          |
| workspaces-and-execution-profiles              |     6 |      4 | `link-anchor` 2, `link-file` 2, `path-ref` 2                  |
| communication-channels                         |     4 |      4 | `front-matter-date` 4                                         |
| partner-program                                |    33 |      3 | `path-ref` 20, `link-file-external` 10, `table` 2             |
| rb-from-source-recipes-and-bootstrap           |    14 |      3 | `path-ref` 11, `table` 3                                      |
| durability-ha                                  |     6 |      3 | `path-ref` 3, `front-matter-date` 2, `link-anchor` 1          |
| agent-supervision-anti-halting                 |     4 |      3 | `front-matter-date` 2, `link-anchor` 1, `path-ref` 1          |
| rb-hcr-and-codetracer-integration              |    15 |      2 | `link-file-external` 10, `path-ref` 3, `dup-heading-target` 1 |
| rb-provider-protocols-and-composition          |    12 |      2 | `path-ref` 7, `section-ref` 3, `org-drawer` 2                 |
| agent-fault-injection-and-credential-switching |    10 |      2 | `path-ref` 8, `front-matter-date` 1, `link-anchor` 1          |
| platform-identity-access                       |     9 |      2 | `path-ref` 3, `front-matter-date` 2, `link-file-external` 2   |
| policies-ci-build-nix                          |     9 |      2 | `path-ref` 7, `dup-heading-target` 2                          |
| credential-sync-and-minting                    |     6 |      2 | `path-ref` 4, `front-matter-date` 2                           |
| platform-go-to-market                          |     4 |      2 | `link-file` 2, `path-ref` 2                                   |
| sensitive-data-protection                      |     3 |      2 | `front-matter-date` 2, `path-ref` 1                           |
| reprobuild-implementation-notes                |     2 |      2 | `link-file` 2                                                 |
| login-capture-and-browser-automation           |    11 |      1 | `path-ref` 10, `front-matter-date` 1                          |
| platform-third-party-web-integration           |     5 |      1 | `link-file-external` 2, `path-ref` 2, `link-file` 1           |
| session-import-search-archive                  |     4 |      1 | `section-ref` 3, `front-matter-date` 1                        |
| rb-distributed-cache-and-peer-cache            |     3 |      1 | `path-ref` 2, `link-file` 1                                   |
| usage-limits-and-telemetry                     |     3 |      1 | `path-ref` 2, `front-matter-date` 1                           |
| rb-commercialization-strategy                  |     2 |      1 | `link-anchor` 1, `path-ref` 1                                 |
| bod-privacy-reliability-integration            |     1 |      1 | `link-file` 1                                                 |
| platform-partner-program                       |     1 |      1 | `link-anchor` 1                                               |
| rb-prior-art-comparisons                       |     1 |      1 | `table` 1                                                     |
| vm-harness-and-multi-os-automation             |     1 |      1 | `link-file` 1                                                 |
| workflow-graphs-and-triggers                   |     1 |      1 | `front-matter-date` 1                                         |
| ctfs-container-and-event-model                 |    50 |      0 | `path-ref` 25, `section-ref` 25                               |
| rb-language-conventions-and-cmake              |    40 |      0 | `path-ref` 40                                                 |
| chat-history-encrypted-store                   |    34 |      0 | `section-ref` 30, `path-ref` 4                                |
| rb-sandbox-and-io-monitor                      |    24 |      0 | `path-ref` 24                                                 |
| rb-dsl-package-model-and-stdlib                |    21 |      0 | `path-ref` 21                                                 |
| policies-ops-security-secrets                  |    18 |      0 | `path-ref` 9, `link-file-external` 5, `section-ref` 4         |
| policies-repo-code-quality-testing             |    11 |      0 | `path-ref` 7, `section-ref` 3, `link-file-external` 1         |
| policies-git-branching-landing                 |    10 |      0 | `link-file-external` 10                                       |
| runquota-protocol-and-admission                |     8 |      0 | `link-file-external` 8                                        |
| account-selection-policy                       |     7 |      0 | `path-ref` 7                                                  |
| credential-vault-core                          |     7 |      0 | `path-ref` 7                                                  |
| metacraft-api-gateway                          |     7 |      0 | `section-ref` 4, `path-ref` 3                                 |
| metacraft-api-spikes                           |     7 |      0 | `path-ref` 7                                                  |
| policies-documentation-governance              |     7 |      0 | `link-file-external` 5, `path-ref` 2                          |
| rb-home-profile-and-system-management          |     7 |      0 | `path-ref` 7                                                  |
| review-methodology-and-primers                 |     7 |      0 | `path-ref` 7                                                  |
| customer-identity-sso                          |     6 |      0 | `path-ref` 4, `link-file-external` 1, `section-ref` 1         |
| io-mon-and-stackable-hooks                     |     5 |      0 | `path-ref` 5                                                  |
| rb-cra-marketing-legal                         |     5 |      0 | `path-ref` 5                                                  |
| remote-llm-proxy                               |     5 |      0 | `path-ref` 5                                                  |
| reproos-image-installer-and-config             |     5 |      0 | `path-ref` 5                                                  |
| rb-workspace-and-multirepo                     |     4 |      0 | `path-ref` 2, `section-ref` 2                                 |
| bod-partner-finance                            |     3 |      0 | `path-ref` 3                                                  |
| ctfs-seek-reader-and-format-evolution          |     3 |      0 | `path-ref` 3                                                  |
| platform-admin-operations                      |     3 |      0 | `path-ref` 3                                                  |
| rb-platform-monitoring-backends                |     3 |      0 | `path-ref` 3                                                  |
| rb-cli-surface                                 |     2 |      0 | `link-file-external` 1, `path-ref` 1                          |
| runquota-observation-store                     |     2 |      0 | `path-ref` 2                                                  |
| cross-product-tenancy-and-shared-database      |     1 |      0 | `path-ref` 1                                                  |
| platform-tenancy-isolation                     |     1 |      0 | `path-ref` 1                                                  |
| rb-build-engine-and-incremental-invalidation   |     1 |      0 | `link-file-external` 1                                        |
| rb-locking-and-lock-files                      |     1 |      0 | `path-ref` 1                                                  |
| reproos-product-docs                           |     1 |      0 | `path-ref` 1                                                  |
| runquota-shared-memory-transport               |     1 |      0 | `path-ref` 1                                                  |
| bod-schema                                     |     0 |      0 | none                                                          |
| nim-shm-shared-memory-libraries                |     0 |      0 | none                                                          |
| rb-test-and-benchmark-designs                  |     0 |      0 | none                                                          |
| reproos-attestation-and-remix                  |     0 |      0 | none                                                          |

Clusters with no findings at all: rb-test-and-benchmark-designs, reproos-attestation-and-remix, nim-shm-shared-memory-libraries, bod-schema.

## Precision measurement

Method: for each sample the findings were drawn by `tools/spec_lint.py sample`, a seeded round-robin over the checks and, inside a check, over the primary cluster of each finding (so no check and no cluster dominates). Each drawn finding was verified by hand: the reported line was read in the file and the target was looked up (`ls`, `grep` on headings, `git log`, reading the table rows or drawer lines). Verdicts: TP (the mechanical claim is true and is a defect or a mismatch in the text), FP (the claim is false or the text is not wrong), U (unclear: cannot be decided from the checkout, or depends on intent). A TP is a true defect of the text as written; it is not a judgement that the fix matters.

- Sample 1: 40 findings, seed 20261126, all checks, checker state r2 (after the first calibration steps, before any sample-driven fix).
- Sample 2: 16 findings of `path-ref` and `section-ref`, seed 20261127, checker state r4.
- Sample 3: 16 findings of `path-ref` and `section-ref`, seed 20261128, checker state r5.

Sample 1 result: 28 TP, 6 FP, 6 unclear (of 40). Systematic false-positive causes found and fixed: HTML-like text in a code span stripped from heading slugs (`link-anchor`); runtime/dot-dir paths and coincidental first directories of other repos (`path-ref`); `§` references that belong to another document (`section-ref`, guards added). Samples 2 and 3 were taken on the narrowed `path-ref`/`section-ref` and still found mostly false positives, so those two checks are declared too noisy rather than tuned further.

### Sample 1 (seed 20261126, 40 findings, checks: all; checker state r2 (after custom-id, sibling bare-name and ~ link fixes))

|   # | Check                | Cluster                                   | File:line                                                                                        | Verdict | Evidence                                                                                                                                    | Reported by final checker |
| --: | -------------------- | ----------------------------------------- | ------------------------------------------------------------------------------------------------ | ------- | ------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------- |
|   1 | `dup-heading-target` | policies-ci-build-nix                     | `~/ah/dev/metacraft-dev-guidelines/policies/ci-workflow-standards.md:1656`                       | TP      | two '### Forbidden patterns' headings (lines 1856, 1985); the link silently takes the first                                                 | yes                       |
|   2 | `front-matter-date`  | usage-limits-and-telemetry                | `~/ah/dev/agent-harbor/specs/Session-Analytics.md:4`                                             | TP      | front matter says Draft/2026-06-24; last commits 2026-10-13 are content fixes to the spec                                                   | yes                       |
|   3 | `link-anchor`        | platform-partner-program                  | `~/ah/dev/agent-harbor/platform/specs/Platform-Partner-Program.handoff.md:35`                    | TP      | target heading is '### F4 — Telemetry / usage-reporting ... (detail spec)'; slug does not equal #f4-detail-spec                             | yes                       |
|   4 | `link-file`          | vm-harness-and-multi-os-automation        | `~/m/dev/reprobuild/tools/multi-distro-harness/README.md:4`                                      | TP      | ../../ from tools/multi-distro-harness/ lands inside reprobuild; the link is one level short                                                | yes                       |
|   5 | `link-file-external` | rb-hcr-and-codetracer-integration         | `~/m/dev/reprobuild-specs/Test-Designs/Reprobuild-HCR-In-CodeTracer.md:20`                       | TP      | file exists as spec/Working-with-the-CodeTracer-Repos.md; the stated path does not                                                          | yes                       |
|   6 | `org-drawer`         | rb-store-and-local-caching                | `~/m/dev/reprobuild-specs/Cache-Scope.milestones.org:218`                                        | TP      | ':PROPERTIES:' sits under an indented ' \*\* Heading', which Org does not read as a heading; mechanically correct, plausibly a style choice | yes                       |
|   7 | `path-ref`           | rb-cli-surface                            | `~/m/dev/reprobuild-specs/CLI/README.md:131`                                                     | FP      | describes a runtime marker file of a user workspace, not a repo path (fixed: dot-dir paths skipped)                                         | no                        |
|   8 | `section-ref`        | platform-billing-commercial               | `~/ah/dev/agent-harbor/platform/specs/Platform-Commercial.milestones.org:2207`                   | FP      | '(audit §2.4)' cites another document (fixed: doc-level resolve-rate guard)                                                                 | no                        |
|   9 | `table`              | rb-from-source-recipes-and-bootstrap      | `~/m/dev/reprobuild-specs/recipes/bootstrap/systemd/DEPENDENCY-CLOSURE.md:201`                   | TP      | code span `withHomed // withCryptsetup` splits the row into 8 cells under GFM                                                               | yes                       |
|  10 | `dup-heading-target` | rb-hcr-and-codetracer-integration         | `~/m/dev/reprobuild-specs/HCR/CLI-Integration.md:91`                                             | TP      | two '## Target Selection' headings in CLI/watch.md (lines 63, 324)                                                                          | yes                       |
|  11 | `front-matter-date`  | login-capture-and-browser-automation      | `~/ah/dev/agent-harbor/specs/Interactive-Login-Requests.md:4`                                    | TP      | last_updated 2026-07-15; spec reconciled in commit of 2026-09-30                                                                            | yes                       |
|  12 | `link-anchor`        | rb-workspace-and-multirepo                | `~/m/dev/reprobuild-specs/CLI/dev-env.md:10`                                                     | FP      | heading is '### `repro shell hook <shell>`'; the tag in the code span was wrongly stripped from the slug (fixed)                            | no                        |
|  13 | `link-file`          | partner-program                           | `~/m/dev/metacraft-specs/infrastructure/Reseller-Program.status.org:13`                          | TP      | metacraft-specs has no policies/ directory; target does not exist                                                                           | yes                       |
|  14 | `link-file-external` | trace-filters-and-recorder-conventions    | `~/m/dev/codetracer-specs/milestones/CodeTracer-shell.status.org:568`                            | U       | sibling repo codetracer-rr-backend is not cloned beside the checkout; cannot decide                                                         | yes                       |
|  15 | `org-drawer`         | rb-provider-protocols-and-composition     | `~/m/dev/reprobuild-specs/Project-Provider-Runtime-Protocol.milestones.org:570`                  | TP      | heading wraps onto a second line; the drawer follows body text, so Org does not read it                                                     | yes                       |
|  16 | `path-ref`           | remote-llm-proxy                          | `~/ah/dev/agent-harbor/specs/Remote-LLM-Proxy-Google-Logins.md:278`                              | FP      | path into a third-party repo (gemini-cli) whose first directory coincides with one here (fixed: parent directory must exist)                | no                        |
|  17 | `section-ref`        | codetracer-recorders-ctfs-audits          | `~/m/dev/codetracer-cairo-recorder/AUDIT-CTFS-2026-05.md:210`                                    | U       | 'section 5.6' names an unnumbered heading 'Multi-stream IO event collapse'; number may be from another report                               | no                        |
|  18 | `table`              | codetracer-recorders-ctfs-audits          | `~/m/dev/codetracer-flow-recorder/AUDIT-CTFS-2026-05.md:47`                                      | TP      | row has 4 cells, header 5 (leading '#' cell missing)                                                                                        | yes                       |
|  19 | `dup-heading-target` | policies-ci-build-nix                     | `~/ah/dev/metacraft-dev-guidelines/policies/ci-workflow-standards.md:1618`                       | TP      | second link to the same duplicated '### Forbidden patterns'                                                                                 | yes                       |
|  20 | `front-matter-date`  | long-horizon-and-task-orchestration       | `~/ah/dev/agent-harbor/specs/Agent-Memory.md:4`                                                  | TP      | last_updated 2026-03-17; spec edited 2026-10-21 (hosted task state)                                                                         | yes                       |
|  21 | `link-anchor`        | rb-hcr-and-codetracer-integration         | `~/m/dev/reprobuild-specs/CI-Sharding.md:49`                                                     | TP      | Package-Model.md has no heading 'Test edges'                                                                                                | yes                       |
|  22 | `link-file`          | reprobuild-user-guide-and-agent-docs      | `~/m/dev/reprobuild/docs/agents/Replaces/How-Repro-Replaces-Direnv.md:162`                       | TP      | no Workspace-And-Develop-Mode.md anywhere in the reprobuild checkout                                                                        | yes                       |
|  23 | `link-file-external` | partner-program                           | `~/m/dev/metacraft-specs/infrastructure/billing-service.md:2291`                                 | U       | sibling repo metacraft-billing is not cloned beside the checkout; cannot decide                                                             | yes                       |
|  24 | `org-drawer`         | trace-filters-and-recorder-conventions    | `~/m/dev/codetracer-specs/milestones/Column-Aware-Tracing-And-Deminification.milestones.org:217` | TP      | ':PROPERTIES:' of '\* P3' has no ':END:' before the next heading                                                                            | yes                       |
|  25 | `path-ref`           | policies-documentation-governance         | `~/ah/dev/metacraft-dev-guidelines/policies/user-documentation.md:55`                            | FP      | describes the layout of a target repo, not a file of this checkout (fixed: dot-dir paths skipped)                                           | no                        |
|  26 | `section-ref`        | bod-partner-finance                       | `~/m/dev/metacraft-specs/infrastructure/back-office/partner-finance.md:5855`                     | U       | no §6.4 in the document (heading '6 What single approval still accepts' has no subsections); may cite another spec                          | no                        |
|  27 | `table`              | rb-prior-art-comparisons                  | `~/m/dev/reprobuild-specs/Tool-Comparisons/tool-devenv-vs-reprobuild.md:24`                      | TP      | `devenv container build/copy/run` splits the row into 6 cells under GFM                                                                     | yes                       |
|  28 | `front-matter-date`  | session-core                              | `~/ah/dev/agent-harbor/specs/Multi-Participant-Sessions.md:4`                                    | U       | last commit only repaired links                                                                                                             | yes                       |
|  29 | `link-anchor`        | reprobuild-user-guide-and-agent-docs      | `~/m/dev/reprobuild/docs/user-guide/languages/javascript-typescript.md:17`                       | TP      | heading is 'Mode 1 — layout-as-manifest _(supported for ...)_'; anchor is a prefix of its slug                                              | yes                       |
|  30 | `link-file`          | bod-privacy-reliability-integration       | `~/m/dev/metacraft-specs/infrastructure/back-office/reliability.md:1016`                         | TP      | ../../ from infrastructure/back-office/ is the repo root; target resolves to a non-existent subdirectory                                    | yes                       |
|  31 | `link-file-external` | policies-repo-code-quality-testing        | `~/ah/dev/metacraft-dev-guidelines/policies/how-to-create-new-repositories.md:159`               | U       | ~/ah/dev has no reprobuild-specs sibling; layout-dependent                                                                                  | yes                       |
|  32 | `org-drawer`         | rb-test-edges-daemons-and-resources       | `~/m/dev/reprobuild-specs/Daemon-Process-Priority.milestones.org:310`                            | TP      | same indented-heading drawer pattern as 6                                                                                                   | yes                       |
|  33 | `path-ref`           | cross-product-tenancy-and-shared-database | `~/m/dev/metacraft-specs/infrastructure/cross-product-tenancy-and-collaboration-ux.md:63`        | TP      | isonim-platform/config/src exists but has no tenancy_port.nim (cross-repo, resolved via workspace parent)                                   | yes                       |
|  34 | `section-ref`        | ctfs-container-and-event-model            | `~/m/dev/codetracer-specs/spec/Trace-Files/CTFS-Binary-Format.md:952`                            | FP      | 'struck there ... revises §5.1.4' cites another document (still reported by the final checker)                                              | yes                       |
|  35 | `table`              | bod-core-design                           | `~/m/dev/metacraft-specs/infrastructure/back-office/metacraft-back-office-database.md:5107`      | TP      | row has 3 cells, header 4 (Status cell missing)                                                                                             | yes                       |
|  36 | `front-matter-date`  | communication-channels                    | `~/ah/dev/agent-harbor/specs/Forge-CI-Provider-Contracts.md:4`                                   | TP      | last_updated 2026-07-17; spec edited 2026-09-25 (CLI consolidation)                                                                         | yes                       |
|  37 | `link-anchor`        | durability-ha                             | `~/ah/dev/agent-harbor/specs/Session-Leadership-Migration.md:140`                                | TP      | three 'Authoritative Requirements (...)' headings; none slugs to the bare anchor                                                            | yes                       |
|  38 | `link-file`          | platform-billing-commercial               | `~/ah/dev/agent-harbor/platform/specs/Platform-Commercial.md:15`                                 | TP      | Platform-Design-Brief.md exists nowhere in the checkout                                                                                     | yes                       |
|  39 | `link-file-external` | rb-cli-surface                            | `~/m/dev/reprobuild-specs/CLI/test.md:64`                                                        | TP      | file exists as spec/Planned-Features/Nim-Parallel-Test-Framework.md; stated path lacks spec/                                                | yes                       |
|  40 | `org-drawer`         | rb-store-and-local-caching                | `~/m/dev/reprobuild-specs/Cache-Scope.milestones.org:240`                                        | TP      | same indented-heading drawer pattern as 6                                                                                                   | yes                       |

### Sample 2 (seed 20261127, 16 findings, checks: path-ref,section-ref; checker state r4)

|   # | Check         | Cluster                               | File:line                                                                             | Verdict | Evidence                                                                                           | Reported by final checker |
| --: | ------------- | ------------------------------------- | ------------------------------------------------------------------------------------- | ------- | -------------------------------------------------------------------------------------------------- | ------------------------- |
|   1 | `path-ref`    | llm-request-capture-active-proxy      | `~/ah/dev/agent-harbor/specs/3rd-Party-Agents/CLIProxyAPI-Comparison.md:10`           | U       | workspace-level repos/cliproxyapi.toml; file absent in this workspace, may exist on another branch | yes                       |
|   2 | `section-ref` | ctfs-container-and-event-model        | `~/m/dev/codetracer-specs/spec/Trace-Files/CTFS-Binary-Format.md:886`                 | U       | 'What the recorder still does is §5.1.5' in a CTFS spec; likely another document                   | yes                       |
|   3 | `path-ref`    | platform-billing-commercial           | `~/ah/dev/agent-harbor/platform/specs/Platform-Commercial.milestones.org:1018`        | FP      | code path in another repo (fixed later: parent directory must exist)                               | yes                       |
|   4 | `section-ref` | metacraft-api-gateway                 | `~/m/dev/metacraft-specs/infrastructure/metacraft-cli.md:388`                         | U       | '§6.2.2's rule' - possessive, document not named in the sentence                                   | yes                       |
|   5 | `path-ref`    | rb-hcr-and-codetracer-integration     | `~/m/dev/reprobuild-specs/HCR/HCR-Overview.md:549`                                    | FP      | C header include path of a runtime API, not a repo file                                            | yes                       |
|   6 | `section-ref` | rb-provider-protocols-and-composition | `~/m/dev/reprobuild-specs/Low-Level-Provider-Protocol.md:422`                         | FP      | 'Interfaces §4.2b/§4.4' names another document (fixed: capitalised word before §)                  | yes                       |
|   7 | `path-ref`    | communication-channels                | `~/ah/dev/agent-harbor/specs/Communication-Channels.md:500`                           | FP      | host name duckdns.org (fixed)                                                                      | no                        |
|   8 | `section-ref` | ctfs-seek-reader-and-format-evolution | `~/m/dev/codetracer-specs/spec/Planned-Features/Trace-Spans.md:290`                   | FP      | 'Section 2.11 of that spec' (fixed: 'of that' no longer self-reference)                            | no                        |
|   9 | `path-ref`    | rb-language-conventions-and-cmake     | `~/m/dev/reprobuild-specs/Language-Conventions/Nim.md:46`                             | FP      | illustrative name src/foo.nim (fixed)                                                              | no                        |
|  10 | `section-ref` | session-import-search-archive         | `~/ah/dev/agent-harbor/specs/Fleet-Session-Archive.md:1406`                           | FP      | line sits in '## 9. Cross-references'; cites other documents                                       | yes                       |
|  11 | `path-ref`    | rb-home-profile-and-system-management | `~/m/dev/reprobuild-specs/Nix-Flake-Migration-Roadmap.md:165`                         | FP      | path in a Nix modules tree of another repo                                                         | yes                       |
|  12 | `section-ref` | workspaces-and-execution-profiles     | `~/ah/dev/agent-harbor/specs/Task-Resource-Management.md:522`                         | FP      | '(§8.2, Durable §4)' mixed with a named other document (fixed: sentence rule)                      | no                        |
|  13 | `path-ref`    | account-selection-policy              | `~/ah/dev/agent-harbor/specs/Credentials-Management.md:2146`                          | FP      | source path in the Codex client, third-party                                                       | yes                       |
|  14 | `section-ref` | policies-ops-security-secrets         | `~/ah/dev/metacraft-dev-guidelines/policies/deployment-security-architecture.md:1135` | U       | '§7.5-§7.6, §15 - the reference implementation of' - document probably named on previous line      | yes                       |
|  15 | `path-ref`    | customer-identity-sso                 | `~/m/dev/metacraft-specs/infrastructure/customer-identity-sso.milestones.org:77`      | U       | infra/scripts/sso-dev-server.sh missing in the sibling infra checkout; branch-dependent            | yes                       |
|  16 | `section-ref` | rb-cra-marketing-legal                | `~/m/dev/reprobuild-specs/Research/CRA-Compliance/Website-IA.md:37`                   | FP      | 'Offering §0' names another document (fixed)                                                       | no                        |

### Sample 3 (seed 20261128, 16 findings, checks: path-ref,section-ref; checker state r5)

|   # | Check         | Cluster                                        | File:line                                                                                      | Verdict | Evidence                                                                                        | Reported by final checker |
| --: | ------------- | ---------------------------------------------- | ---------------------------------------------------------------------------------------------- | ------- | ----------------------------------------------------------------------------------------------- | ------------------------- |
|   1 | `path-ref`    | long-horizon-and-task-orchestration            | `~/ah/dev/agent-harbor/specs/Agent-Memory.md:149`                                              | FP      | runtime memory file name, not a repo file                                                       | yes                       |
|   2 | `section-ref` | platform-identity-access                       | `~/ah/dev/agent-harbor/platform/specs/Enterprise-Control-Plane.milestones.org:759`             | FP      | 'Enterprise Admin Console ... (§6.3)' cites another spec by name in words                       | yes                       |
|   3 | `path-ref`    | platform-billing-commercial                    | `~/ah/dev/agent-harbor/platform/specs/Platform-Commercial.milestones.org:1018`                 | FP      | code path in another repo                                                                       | yes                       |
|   4 | `section-ref` | chat-history-encrypted-store                   | `~/ah/dev/agent-harbor/specs/Chat-History-Sync-State.md:1129`                                  | TP      | document has §6.1-§6.5 only; 'as §6.6 intends' dangles (6.5 was dropped)                        | yes                       |
|   5 | `path-ref`    | rb-home-profile-and-system-management          | `~/m/dev/reprobuild-specs/Reprobuild-Dev-Environments.milestones.org:702`                      | FP      | script of the reprobuild repo cited from a specs repo                                           | yes                       |
|   6 | `section-ref` | customer-identity-sso                          | `~/m/dev/metacraft-specs/infrastructure/customer-identity-sso.Threat-Model.md:196`             | FP      | policy §1.3 is cited; this threat model has only §1.1                                           | yes                       |
|   7 | `path-ref`    | agent-fault-injection-and-credential-switching | `~/ah/dev/agent-harbor/specs/3rd-Party-Agents/Grok-Build.md:592`                               | FP      | document name of a third-party docs set                                                         | yes                       |
|   8 | `section-ref` | policies-repo-code-quality-testing             | `~/ah/dev/metacraft-dev-guidelines/policies/repo-requirements.md:53`                           | FP      | '§ 2.1 there' cites another document                                                            | yes                       |
|   9 | `path-ref`    | session-core                                   | `~/ah/dev/agent-harbor/specs/Session-Events.md:602`                                            | TP      | crates/ah-acp-bridge/src/ has no acp_types.rs                                                   | yes                       |
|  10 | `section-ref` | rb-provider-protocols-and-composition          | `~/m/dev/reprobuild-specs/Typed-Extension-Interfaces-And-Provider-Libraries.milestones.org:53` | U       | companion spec has no §0; may cite another spec                                                 | yes                       |
|  11 | `path-ref`    | ctfs-container-and-event-model                 | `~/m/dev/codetracer-specs/spec/Trace-Files/CTFS-Binary-Format.md:3228`                         | FP      | test file of the recorder repo cited from a spec repo                                           | yes                       |
|  12 | `section-ref` | metacraft-api-gateway                          | `~/m/dev/metacraft-specs/infrastructure/metacraft-cli.md:388`                                  | U       | possessive '§6.2.2's rule'; document not named                                                  | yes                       |
|  13 | `path-ref`    | rb-locking-and-lock-files                      | `~/m/dev/reprobuild-specs/Named-Lock-Files.md:3321`                                            | FP      | historical file name in a rename note                                                           | yes                       |
|  14 | `section-ref` | session-import-search-archive                  | `~/ah/dev/agent-harbor/specs/Fleet-Session-Archive.md:1407`                                    | FP      | line sits in the cross-references section of the document                                       | yes                       |
|  15 | `path-ref`    | rb-store-and-local-caching                     | `~/m/dev/reprobuild-specs/Distribution-And-Packaging.md:182`                                   | FP      | implementation file of another repo                                                             | yes                       |
|  16 | `section-ref` | workspaces-and-execution-profiles              | `~/ah/dev/agent-harbor/specs/Task-Resource-Management.md:583`                                  | FP      | '**8.4 Resume ...**' is a bold numbered paragraph of the document (fixed: counted as a section) | no                        |

## Limits of this measurement

- 72 verdicts on 775 findings; per-check samples are small (3 to 5 for most checks), so the per-check precision figures are indications, not estimates with usable error bars. Only `path-ref` and `section-ref` have 20 verdicts each.
- `dup-heading-target` (3 findings) was sampled exhaustively; the other usable checks were sampled 4 to 5 findings out of 21 to 37.
- Recall was not measured. A clean file may still have defects these checks cannot see (links in reference style `[t][ref]` with an undefined `ref`, spans of code crossing lines, Org links other than `[[file:..]]`, link text in HTML `<a href>`).
- The sample verdicts were made by the author of the checker. The `U` items would need a second reader.
- Absolute `/path` links, links with `<`, `{`, `$`, `*` and URLs are never checked (documented in the module docstring).
- `front-matter-date` only looks at YAML front matter; most specs state their status in a `> **Status:**` block and are not covered.

## What the guide would do next (not done)

`ah-lib/guides/Provisional-Issues.md` is a draft under test. Reading it, a finding that comes from a deterministic check is "measured" rather than "provisional": the program demonstrates the defect by itself (a missing file is missing, a ragged row is ragged). The guide would therefore have each usable finding **filed open**, in the `issues/` folder of the owning specs repo, with the quote and the check id as its record, after the filer syncs the repo, searches open and resolved issues, and grounds the expectation in a spec. The checker is its own regression test: once the link is fixed the finding disappears from the next run.

Not done here, by instruction: nothing was filed, no issue folder was touched, `ah ask` was not run. Candidates for filing, if the manager decides to, are the 33 `link-file`, 25 `link-anchor`, 3 `dup-heading-target`, 21 `table` and 37 `org-drawer` findings (119 in total, all in `experiment/spec-lint-findings.json`, each with id, file, line and quoted text). `path-ref` and `section-ref` should not be filed in bulk; by the sample they are mostly not defects. The guide does not say what to do with a check that is mostly false, so that is a gap to record in the friction log by the manager (this task was told not to write it).

## Reproducing

```sh
cd milestones/2026-11-25-Spec-Review-Campaign.data
python3 -I tools/test_spec_lint.py
python3 -I tools/spec_lint.py run --master master-table.json --json /tmp/findings.json
python3 -I tools/spec_lint.py sample --json /tmp/findings.json --n 40 --seed 20261126
```

The findings JSON in `experiment/` additionally carries `precision_samples`, added by hand after verification; re-running the tool does not reproduce that key. The tool's output depends on the contents of the checkouts at run time (they move), so a later run will differ.
