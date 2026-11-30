<!-- cspell:disable -->

# Filing report: batch mdg-b2 (metacraft-dev-guidelines, 2 clusters)

> Manager-only document. It names private repositories and paths. Both repositories touched are private.

Date: 2026-11-28. The `file_first` set had 10 findings (all HIGH from the finder), from clusters `policies-ci-build-nix` (5) and `policies-documentation-governance` (5). The 35 `deferred` findings were not touched.

## Counts

|                                               |                                                                                                                                                                                                                    |
| --------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| Checked                                       | 10                                                                                                                                                                                                                 |
| Held as written                               | 5 (F01, F03, F05, F07, F09)                                                                                                                                                                                        |
| Held in part (with corrections)               | 5 (F02, F04, F06, F08, F10)                                                                                                                                                                                        |
| Rejected                                      | 0                                                                                                                                                                                                                  |
| Duplicates                                    | 0 (one related record cited: native-ci lock publication, for F03)                                                                                                                                                  |
| Records filed                                 | 10                                                                                                                                                                                                                 |
| Filed provisional                             | 5 (F02 and F04 `provisional (awaiting decision)`; F05, F06, F10 `provisional`)                                                                                                                                     |
| Moved to open                                 | 5 (F01, F03, F07, F09 `open`; F08 `open (awaiting decision)`). These were demonstrated by a comparison or a shell probe before filing, so they went in as `open` directly, as Provisional-Issues.md step 1/5 says. |
| Specs changed                                 | 3 (F01, F07, F09)                                                                                                                                                                                                  |
| Records then closed (spec fixed, no gap left) | 3 (F01, F07, F09)                                                                                                                                                                                                  |
| Plans filed                                   | 0 (the F01 implementation gap is already planned: `milestones/CI-Test-Coverage.milestones.org`)                                                                                                                    |
| Waiting in the ledger                         | 0                                                                                                                                                                                                                  |
| Precision (held ÷ checked)                    | 10/10 = 1.0 counting held-in-part; 5/10 = 0.5 as written                                                                                                                                                           |

Corrections the checkers made to the held-in-part findings: severity HIGH → medium in all five, plus a narrowed claim each time. F02: PM-27 already sends the reversal of an approved decision to a branch; what is missing is a binding between an approval and a revision. F06: the finder's example is already forbidden by §3.2. F10: the grant and trigger layers are inconsistent rather than irreconcilable, and the hash-chain failure is conditional. Among the findings held as written, the checker also lowered F03, F05 and F09 to medium. I narrowed F05 myself: the guard's `workflows` input defaults to every workflow file, so the blind spot is only "no guard-carrying workflow runs on the mainline", plus the inference from leftover branch names.

## Where the records went (preflight)

- Owner of every cited document: `metacraft-labs/metacraft-dev-guidelines` (private, mainline `latest`; tip `cff5b37` when I checked, 3 commits after the bundle's `0709926`, none touching the cited passages except `ci-shared-dev-env.md` §3.3, which no finding cites).
- Tracker: `metacraft-labs/metacraft-pm/issues/` (private, `latest`, direct push). The precedent report gives the reason: dev-guidelines has no `issues/` and its sidecar names no governor, so `policies/recording-issues.md` step 3 applies. I used the tracker's own Markdown record shape, with Kind/Severity/Source rows and `## Confirmation` / `## Decision needed` as the existing provisional records there do.
- Access: ADMIN on both (`gh repo view`). No managed hooks in either clone; no `--no-verify`.
- Clones: full history. The `--filter=blob:none` clone made the pickaxe hang, so I searched in a plain full clone of metacraft-pm (see the friction notes).
- Bound: 5 provisional dev-guidelines records existed before this batch, and this batch added 5, so there are now 10. I recounted just before pushing.

## Records (metacraft-pm, branch `latest`, all pushed)

| F   | Record under `issues/`                                                                                         | Filed     | Status                          | Spec change (dev-guidelines) | Closed    |
| --- | -------------------------------------------------------------------------------------------------------------- | --------- | ------------------------------- | ---------------------------- | --------- |
| F01 | `2026-11-28-cross-repo-builds-lets-a-required-test-skip-to-green-when-a-sibling-is-missing.md`                 | `2bf9c76` | open                            | `6fe47b9`                    | `3357d86` |
| F02 | `2026-11-28-an-approved-spec-status-is-not-bound-to-the-revision-it-approved.md`                               | `3f84660` | provisional (awaiting decision) | —                            | —         |
| F03 | `2026-11-28-the-record-store-example-resolves-siblings-from-a-commit-other-than-the-one-under-test.md`         | `4e902cb` | open                            | proposed only                | —         |
| F04 | `2026-11-28-live-docs-publishes-documentation-for-unreleased-software-that-pm-21-ties-to-its-release.md`       | `d53e813` | provisional (awaiting decision) | —                            | —         |
| F05 | `2026-11-28-the-trigger-guard-cannot-run-when-every-workflow-carrying-it-is-filtered-off-the-mainline.md`      | `9ac8144` | provisional                     | —                            | —         |
| F06 | `2026-11-28-the-documentation-provenance-gate-does-not-tie-a-behaviour-claim-to-what-its-test-asserts.md`      | `71b2aa3` | provisional                     | —                            | —         |
| F07 | `2026-11-28-the-nix-dev-exec-row-drops-every-argument-after-the-command-name.md`                               | `775fc1e` | open                            | `3f9b8db`                    | `519246a` |
| F08 | `2026-11-28-pm-17-permits-a-public-link-to-a-private-document-that-public-docs-referencing-specs-prohibits.md` | `fd1aa5d` | open (awaiting decision)        | — (owner's decision)         | —         |
| F09 | `2026-11-28-the-full-log-preservation-example-lets-tee-mask-a-failing-test.md`                                 | `d9a8a0c` | open                            | `c9fb7a5`                    | `4eca4d7` |
| F10 | `2026-11-28-a-bitemporal-correction-needs-an-update-that-the-prescribed-immutability-trigger-rejects.md`       | `cd77e95` | provisional                     | —                            | —         |

The `metacraft-pm` tip after the last push is `3357d86`; the `metacraft-dev-guidelines` tip is `6fe47b9`. Every record and closure is its own path-limited commit with a Conventional Commits body and no trailers.

## Confirmation evidence (stage D)

- F01, F03, F08: a grep over the documents at `cff5b37` shows both statements standing. The command and its output are in each record.
- F07: a shell probe of `bash -lc "$@"` (`prog test` receives no argv and exits 0), plus a comparison with metacraft-github-actions `setup-dev-env/action.yml:796` (`--command "\$@"`, correct). The implementation was already right, so only the policy was wrong.
- F09: a probe of `bash -e` against `bash -eo pipefail` (exit 0 against 1). An org code search (default branches) found 36 workflow files that pipe into `tee`. A YAML scan of them found unprotected test steps only in `nim-stackable-hooks` `stable` (`74ee521`); its mainline `dev` (`d715806`) already sets `shell: bash`.
- Both checkers' JSON verdicts are summarised in `checks.json`.

## Spec changes (stage E)

- `3f9b8db` `ci-shared-dev-env.md` §1 states that `dev-exec` takes an argument vector, forwards every argument unchanged and exits with the command's status. The Nix row is now `nix develop --command "$@"`, and the PowerShell row describes what the wrapper does.
- `c9fb7a5` `ci-workflow-standards.md` "Full Log Preservation": the example gets `shell: bash` and `mkdir -p test-logs`, plus the rule for any step that pipes into `tee`.
- `6fe47b9` `cross-repo-builds.md` §3: the skip on a missing sibling is limited to developer machines and non-gating jobs. A required job fails with an `error:` line, with a link to the CI-standard rule.
- Gates: `check-links` is at budget (0 in-repo broken links, the same 23 out-of-repo links as the baseline, and the new anchor resolves). `check-markdown` fails at a clean `cff5b37` with nixpkgs' markdownlint-cli2 v0.21.0 (227 findings against a budget of 0), so I diffed against that baseline: my edits add 0 findings and remove 2. No edited passage carries an "Approved" status (the one approval in `ci-shared-dev-env.md`, §3.3's dated clarification, is in a section I did not touch); I added none. The F02 record's gap applies to that pattern.

## Proposed amendments I did not make (not confident, or not mine to decide)

1. **F03.** Make the record-store example's `SELF_SHA` `github.sha` on push with no fallback. For `pull_request`, either resolve the head's record or write the merge commit's lock first; both refuse a missing record. The choice belongs to whoever owns `Unified-Locking-And-Hooks.md` (reprobuild-pm).
2. **F08.** Proposed answer: no public link to a private document, ever. That means rewriting PM-17's second bullet and following it in PM-23. The developer decides.
3. **F02 / F04.** Decisions on what an "Approved" status binds to, and on which version published docs describe. Both records list the options and what each changes.
4. **F01 follow-up.** `cross-repo-builds.md` now says a non-gating job may skip, but neither it nor the CI standard says how a recipe tells a non-gating job from a required one (for example an explicit opt-in variable). I left the mechanism unspecified rather than invent a name.
5. **Side corrections, not filed (below the bar).**
   - `project-management-repositories.md` line 208 calls the direct-push rule "PM-23", but direct push is PM-24 (PM-23 is the public-`docs/` boundary).
   - `public-docs-referencing-specs.md` §3 and §5 still name `*-specs` repositories, so its review grep misses the `-pm` names. The record for F08 notes this.

## What only a live run or an operator decision can settle

- F05: the fixture-repository test of `assert-workflow-triggers` (a leftover `dev` beside `live`), in metacraft-github-actions.
- F06: whether the `isonim-docs` F2 checker exists, and the fixture-page test against it.
- F10: the PostgreSQL test of the prescribed grant, trigger and hash chain.
- F04: finding a production docs page that documents unreleased behaviour.
- F02, F04, F08: the developer's decisions; F03: the lock-mechanism owner's choice.
- F09: workflows on branches other than the default were not searched; the code search covers default branches only.
- F01: which consumer `ensure-*` recipes still exit 0 in required jobs. The CI-Test-Coverage audit covers this.
- Whether `nim-stackable-hooks` `stable` is due a promotion from `dev`.

## Deviations and disclosures

- Network use beyond git with the two target repositories:
  - read-only `gh api` and `gh search code` against the metacraft-labs org: the visibility of the repositories, the code of the public actions repository, the workflow files of 36 repositories, and two branch listings;
  - a blob-filtered clone of the public `metacraft-github-actions`, in the scratchpad.

  No queries carried user details.

- Checkers: 2 sub-agents. Each worked on its own clones of both repositories (`checkers/c1`, `checkers/c2`) and was given only the finding text and the check.md instructions, with five claims per checker.
- Nothing ran in any shared checkout. No heavy builds ran. The only Nix use was `nix shell` for markdownlint-cli2, lychee, jq, typos and python3 with pyyaml.

STAGE E DONE
STAGE F DONE
