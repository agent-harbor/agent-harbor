<!-- cspell:disable -->

# r5mdg filing report: metacraft-dev-guidelines, cluster policies-ci-build-nix

Date: 2026-11-29. This batch had 10 `file_first` findings, all on `policies/ci-workflow-standards.md`, `policies/ci-shared-dev-env.md` and `policies/cross-repo-builds.md`. The 11 `deferred` findings were not touched.

STAGE A DONE · STAGE B DONE · STAGE C DONE · STAGE D DONE · STAGE E DONE · STAGE F DONE

## Preflight (A)

- **Owner and tracker.** All three documents belong to `metacraft-labs/metacraft-dev-guidelines` (private, mainline `latest`). That repository has no `issues/` folder, so its records go to `metacraft-labs/metacraft-pm/issues/` (private, `latest`), as `precedent/filing-report-metacraft.md` and x3mdg did. `gh` reports ADMIN on both. The shared actions in `metacraft-labs/metacraft-github-actions` are public, so nothing was filed or pushed there.
- **Clones.** Full-history blobless clones live under `work/`. The archive search used a bare full clone (`work/pm-hist.git`); see the friction note.
- **Tip check.** The reviewed commit `24a2782` was the tip of metacraft-dev-guidelines `latest` when I started.
- **Bound.** metacraft-pm already held at least 10 unconfirmed records on metacraft-dev-guidelines documents, so the bound was reached. I therefore filed only records I could demonstrate (status `open`). The two findings that need a live run went to `ledger-waiting.json`.
- **HOLD.** No push to agent-harbor or platform was needed, so none was made. Nothing is pending push.

## Checks (B), most severe first

All ten findings came in as HIGH. Eight got an independent sub-agent, two at a time, each in its own copy (`work/check-A`, `work/check-B`). Each sub-agent was given only `guides/check.md` filled with its finding. I checked findings 5 and 6 myself with a grep at the tip, because each already had an open, demonstrated record. Every verdict, with its quotes, is in `checks.json`.

| #   | Finding                                                        | Verdict                                                                                                                                             | Outcome                                                                                                                                   |
| --- | -------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------- |
| 1   | S3 mirror is non-blocking with no persistence check            | holds                                                                                                                                               | duplicate of the open S3-mirror record; the checker's run of `mirror.sh` (exit 0 with no credentials and with an unreachable store) added |
| 2   | Standard CI Template breaks § 1's storage and capture rules    | holds                                                                                                                                               | **filed open** (comparison)                                                                                                               |
| 3   | No trust boundary between PR code and the S3 write credentials | holds in part: credential enforcement is unspecified, but run-scoped keys exist and fork PRs get no secrets                                         | ledger (needs infra key permissions)                                                                                                      |
| 4   | Five-leg matrix vs disabled Windows x64 pool                   | holds in part: "ephemeral" wording and the missing `dev-env-ready` hold; no misrouting or queueing in metacraft-labs today                          | duplicate of the open five-leg record; two new contradictions added                                                                       |
| 5   | Record-store example uses `base.sha`                           | holds                                                                                                                                               | duplicate (4th sighting); line added                                                                                                      |
| 6   | Self-hosted-only rule vs `CI_RUNNER_MODE`                      | holds                                                                                                                                               | duplicate; line added                                                                                                                     |
| 7   | `dev-exec` interface boundary (action vs reusable workflow)    | holds in part: the policy is wrong, but the shared action already implements the step-level interface                                               | **filed open** (comparison), spec fixed, closed                                                                                           |
| 8   | CI runs a newer Reprobuild than the fleet                      | **does not hold (below the bar)**: § 3.3 already says what a green job proves, the divergence ends when a named PR merges, and no gate relies on it | not filed                                                                                                                                 |
| 9   | Reprobuild/direnv artifact-path contract                       | holds in part: the contract is missing; the target-name mismatch is already acknowledged                                                            | ledger (needs a live cache-hit run)                                                                                                       |
| 10  | Sharding example uses nonexistent libtest options              | holds                                                                                                                                               | **filed open** (run), spec fixed, closed                                                                                                  |

## Filed and confirmed (C, D)

Every record is in metacraft-pm `issues/` on `latest`, reached by fast-forward pushes. All new records were demonstrated before filing, so each was filed `open` and none `provisional`.

| Commit    | What                                                                                                                                                                                                                                                   |
| --------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `dcc24ce` | Dated evidence added to four existing records (findings 1, 4, 5, 6)                                                                                                                                                                                    |
| `2144869` | `2026-11-29-the-standard-ci-template-captures-no-log-file-and-mirrors-nothing-to-the-in-house-store.md` (finding 2). Shown by a grep comparison of § 1, § In-house artifact store and the template.                                                    |
| `d337f3b` | `2026-11-29-the-test-sharding-recipe-passes-libtest-options-that-do-not-exist-so-every-shard-fails.md` (finding 10). Shown by running the recipe with cargo 1.95.0: `error: Unrecognized option: 'skip-count'`, exit 101. Control: 10 passed.          |
| `67e62c6` | `2026-11-29-ci-shared-dev-env-promises-dev-exec-to-the-job-that-calls-a-reusable-workflow-which-cannot-provide-it.md` (finding 7). Shown by comparing the policy with `setup-dev-env/action.yml` and its README at metacraft-github-actions `648b34c`. |
| `4bc3463` | Closes the sharding record (fixed by the spec change)                                                                                                                                                                                                  |
| `91b4788` | Closes the `dev-exec` record (fixed by the spec change; the code already matches)                                                                                                                                                                      |
| `0067d63` | Template record: § Gap from the policy to the implementation                                                                                                                                                                                           |

markdownlint-cli2 and typos (from nixpkgs) report nothing in the touched records.

## Spec changes (E)

These are in metacraft-dev-guidelines `latest`, path-limited and pushed by fast-forward (`24a2782..0bad157`). I read `guides/Spec-Driven-Development.md` first; the repository has no `specs/Spec-Writing.md`. No approval status was added or changed.

| Commit                                                                                        | Change                                                                                                                                                                                 | Gap record                                                                                                                                                                                                                                                                                                            |
| --------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `3844838` docs(ci-workflow-standards): shard tests with nextest's partitioner                 | The recipe becomes `cargo nextest run --all-targets --partition count:{{shard}}/{{total}}`                                                                                             | None needed. I checked it in a ten-test crate: the shards ran 3, 3, 2 and 2 distinct tests, all exit 0. An org code search (default branches only) found no repository that copied the old recipe. Record closed in `4bc3463`.                                                                                        |
| `1b82547` docs(ci-shared-dev-env): say which component gives a job dev-exec                   | § 1 names the `setup-dev-env` composite action as what puts `dev-exec` on `PATH` for later steps of the same job, and says the § 3 reusable workflow runs a whole job                  | None needed for the new text: metacraft-github-actions `648b34c` `setup-dev-env/action.yml` (`using: "composite"`, adds to `$GITHUB_PATH`) already matches. The missing `test-with-dev-env.yml` is already planned in `2026-11-29-the-shared-dev-env-example-matrix-...md` § Gap, item 2. Record closed in `91b4788`. |
| `0bad157` docs(ci-workflow-standards): make the standard template capture and mirror its logs | Each template job writes `test-logs/` in the step under `shell: bash`; the intro points each job to the in-house store's mirror step instead of repeating it three times (the DRY fix) | metacraft-pm `2026-11-29-the-standard-ci-template-...md` § Gap from the policy to the implementation (`0067d63`): (1) the retention decision, owned by the S3-mirror record; (2) a search for workflows that copied the bare-command template                                                                         |

**Proposed amendments, not made:**

- **Finding 2, retention.** The template still uploads with `retention-days: 30` while § In-house artifact store says 1 day. The S3-mirror record leaves "1 day or 30" to the CI policy owner, so I did not choose.
- **Finding 2, the shared mirror action.** I did not put `mirror-artifacts-s3` into the template. The policy never names that action, and its default key (`<basename>/<run_id>`) lacks the attempt and leg that the policy's own key rule requires.
- **Finding 8.** `ci-shared-dev-env.md` § 3.3 carries dated deployment state ("checked 2026-11-28, `infra` `live` (`f33ed17b`) still installs reprobuild `d6f04a28` ... infra PR #2525 ... is blocked"). That is status, not design. It belongs in an infra issue, with § 3.3 keeping only the rule. This is the owner's call; it is below the bar for an issue.
- **Finding 3.** A rule of the form "the S3 credential can write only under its run's prefix and cannot overwrite or delete; jobs that hold it run on ephemeral runners" needs the infra owner, and the ledger plan has to be carried out first.

## Counts

- Checked: 10. Held: 5 (#1, 2, 5, 6, 10). Held in part: 4 (#3, 4, 7, 9). Rejected: 1 (#8, below the bar, for the reasons above). Duplicates: 4 (#1, 4, 5, 6; evidence added, none filed again).
- **Precision:** 9/10 = 0.90 counting holds plus holds in part; 5/10 counting only full holds.
- Filed as provisional: 0. Filed and moved to open: 3 (#2, 7, 10). Closed after the spec fix: 2 (#7, 10).
- Specs changed: 3 commits. Plans filed: 0 milestones files and 1 gap section in a record. Waiting in the ledger: 2 (#3, 9).
- Already specified: 0 (neither reviewer miss nor spec lags code).

## What only a live run or an operator decision can settle

- **#3:** the Garage key's real permissions (overwrite, delete, prefix scope). This needs infra `scripts/s3-artifact-store`, which was not read here.
- **#9:** whether `repro build` writes a store-fetched output into the sibling checkout on a cache hit.
- **The S3-mirror record's decision** (GitHub copy retention, and the signal for a lost durable copy). It blocks the rest of the template record.
- **Template on Windows:** the template's `shell: bash` steps and the mirror step on the Windows legs have not been run there (the S3-mirror record already covers the mirror half).
- **Manager decision (friction note):** whether to stop re-dispatching this cluster, since four of ten findings were rediscoveries.

## Disclosures

- I ran a read-only `gh search code` and `gh api` over the metacraft-labs org to look for copies of the sharding recipe. No other network use beyond clones, fetches and pushes to the two private repositories.
- I fetched cargo, rustc, gcc and cargo-nextest from nixpkgs into the Nix store for the demonstration. The scratch crate is under the session scratchpad. No heavy build was run.
- The five markdownlint errors in `ci-workflow-standards.md` (MD060, tables) are there before and after my change. I checked this by linting both versions.
