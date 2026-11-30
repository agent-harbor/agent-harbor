<!-- cspell:ignore landcheck -->

# Spec-Review Campaign — data directory

Companion data of
[`../2026-11-25-Spec-Review-Campaign.milestones.org`](../2026-11-25-Spec-Review-Campaign.milestones.org).
The `.milestones.org` file is the plan and the status index. This directory holds
what the plan refers to. Everything here is committed so that a session which
has lost its context can resume from the repository alone.

## Resume protocol (read this first after a restart or compaction)

1. Read the plan's `* Document` drawer: `:current_milestone:` and `:next_steps:`.
2. Read [`decisions.md`](decisions.md) for the open and settled decisions.
3. Read [`friction-log.md`](friction-log.md) tail: the last entries say what
   went wrong most recently.
4. Read `ledgers/` for the per-cluster state (`ledgers/<wave>.md`).
5. Check `git log -- milestones/2026-11-25-Spec-Review-Campaign*` for what was
   committed since.
6. Do not trust a previous session's claim that something ran. Check the
   artifact (bundle file, raw review answer, issue record) exists.

## Manager window and monitoring

- The manager session runs in tmux window `spec-review` (options `@role=manager`,
  `@manager_session=<host>:claude:<id>`, `automatic-rename off`). Cite it as
  `<host>:spec-review`. A restarted manager re-applies the same name and options.
- A **session-only cron job** (every 20 minutes, at :07, :27 and :47) checks
  commits, uncommitted work, spawned sessions (by process liveness), disk
  against the 42 GiB floor, and saved review answers. It does not survive the
  session and expires after 7 days. **Recreate it after every restart** with the
  prompt recorded in `monitor-prompt.md`.
- Every session the manager spawns on another host is a window named
  `<topic>@spec-review`, launched with `fleet-campaign launch`, and is covered by
  the same check.

## Sessions launched on other hosts

| Window                                                                                                                                                                                                                             | Host              | Workspace                                                      | Job                                                                                                                                                                                                                              | Launched                                   |
| ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ----------------- | -------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------ | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `nixos-ci-bare-002:fix-ah-bundle@spec-review` (replaces the arch window, killed twice by the kernel OOM killer on 2026-11-26)                                                                                                      | nixos-ci-bare-002 | `~/ah/spec-review-fixes` (cut with `repro branch --unstable`)  | land the two `ah bundle` issue records on `agents`, then fix both (tests first, adversarial review, one commit each)                                                                                                             | arch 2026-11-26 01:40 EET; moved 03:15     | **CLOSED 2026-11-26 15:55 EET: both issues and the three follow-up items landed (see `amendments.md` for the spec change), `bundle-fixes` unregistered; workspace `~/ah/spec-review-fixes` still on disk, to remove.** |
| `nixos-ci-bare-002:attach-feature@spec-review` (continuation; the first incarnation on arch was OOM-killed at 04:02 EET and its work exported to `~/spec-review-issues/attach-wip.bundle` and `attach-staged.patch` on both hosts) | nixos-ci-bare-002 | `~/ah/spec-review-attach` (cut with `repro branch --unstable`) | verify and file two `ah ask` issues (probably landed already as `089d377ab9`); design and prototype real file attachments for `ah ask` on branch `feat/ask-real-attachments` with a `Proposed` spec amendment that is NOT landed | continuation launched 2026-11-26 04:30 EET |

Brief: `scratchpad/arch/fix-ah-bundle.prompt.md` (not in the repository; the
brief is reproduced by the plan's M2 notes and the issue records). Expected final lines:
`ISSUE <file> FIXED` for each of the two issues. Close the window with
`fleet-campaign close arch fix-ah-bundle --manager spec-review --reason completed`
after `fleet-campaign landcheck`, then remove `~/ah/spec-review-fixes` on arch.

## Parallel work in flight (started 2026-11-26)

In-process sub-agents of the manager session; they die with it, so after a
restart treat their output files as possibly partial and re-check them. They do
not commit: the manager commits their files, path-limited, one at a time. None
submits anything online.

| Job                                                                                                           | Milestone          | Output (under this directory)                                                                                           |
| ------------------------------------------------------------------------------------------------------------- | ------------------ | ----------------------------------------------------------------------------------------------------------------------- |
| Bundle generator and pilot bundles in three shapes                                                            | M2                 | `tools/gen_bundles.py`, `tools/test_gen_bundles.py`, `experiment/pilot-bundles.md`; bundles in the manager's scratchpad |
| Experiment protocol draft                                                                                     | M3                 | `experiment/protocol.md`, `experiment/scoring-sheet.md`                                                                 |
| Service limits (code and public docs, no live probes)                                                         | M3                 | `experiment/service-limits.md`                                                                                          |
| Which hosts can run browser reviews                                                                           | M3/M4, decision D4 | `experiment/review-hosts.md`                                                                                            |
| File the defects the clustering pass found, in the repositories that own them (a live use of the draft guide) | M2/M7 input        | issues in the owning repositories; friction entries appended to `friction-log.md`                                       |

## Landing through the queue

The agent-harbor fix branches land through the `agents` landing queue (decision
S11). Register a branch with
`python3 scripts/land_queue.py register --store <workspace>/.repro/records --repo agent-harbor --branch <branch> --session <host>:<window>@spec-review --manager m4:spec-review --host <host> --unverified`
(the hub could not verify tmux handles on 2026-11-26), after cloning
`https://github.com/agent-harbor/agent-harbor-manifests.git` (branch `latest`)
into `<workspace>/.repro/records`. Registered so far: `bundle-fixes`. Never
register `feat/ask-real-attachments`: every push of a registered branch is a
landing request. Check state with `python3 scripts/land_queue.py status | grep <branch>`;
close with `land_queue.py close` when the session ends.

## Parallel work in flight, round 2 (started 2026-11-26 18:40 EET)

Sub-agents of the manager session (they die with it; their outputs are possibly partial after a
restart) and one fleet window. No online submission anywhere.

| Job                                                                                                                                                                                                                                  | Output                                                                                 |
| ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | -------------------------------------------------------------------------------------- |
| Cell-run harness with an approval guard (refuses to submit without `experiment/SUBMISSIONS-APPROVED` naming a person and a budget)                                                                                                   | `tools/run_cell.py`, `tools/test_run_cell.py`, `tools/RUN-CELL.md`                     |
| Review prompts per cluster and format, wave ledgers in the standard milestones format                                                                                                                                                | `tools/make_prompts.py`, `ledgers/*.milestones.org`, `experiment/prompts-README.md`    |
| Deterministic document checks (links, anchors, tables, fences, section references) over the 75 first-wave clusters; candidate findings only, nothing filed                                                                           | `tools/spec_lint.py`, `experiment/spec-lint-report.md`                                 |
| Re-pack the 75 clusters from clean mainline snapshots with a provenance header (decision D3, no operator checkout touched)                                                                                                           | `tools/gen_bundles.py` (`--snapshot-rev`), `experiment/mainline-repack.md`             |
| `nixos-ci-bare-002:bundle-m6@spec-review`: `ah bundle` provenance header, real `--max-tokens` splitting, primer cap, `--list` sizes; spec amendment `Proposed` on `feat/bundle-provenance-and-splitting`, not registered, not landed | branch on origin; questions in `~/spec-review-issues/bundle-questions.md` on that host |
| Second independent verification of the attachments branch (running since 17:35)                                                                                                                                                      | `experiment/attachments-verification-2.md`                                             |

The real gate on submissions is `experiment/SUBMISSIONS-APPROVED`: it does not exist, and nobody but
the operator creates it.

## Contents

| Path              | What                                                                                                                                                                                                                                                     |
| ----------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `clusters/`       | Raw cluster proposals from the first clustering pass (2026-11-25), one `.md` and `.json` per repo group. Schema: `[{name, repo, rationale, primer, files, est_tokens, seams, notes}]`. These are inputs, superseded by `master-table.md` once M1 is done |
| `master-table.md` | (M1) The merged, verified, prioritized cluster table. The single list the campaign works from                                                                                                                                                            |
| `decisions.md`    | Open and settled decisions, with who decided and when                                                                                                                                                                                                    |
| `friction-log.md` | Append-only log of every point where a tool, spec or guide was wrong, ambiguous or missing a step. Feeds M7 and M6                                                                                                                                       |
| `experiment/`     | (M3–M5) Experiment protocol, raw answers, scoring sheets, analysis                                                                                                                                                                                       |
| `ledgers/`        | (M8+) Per-wave refinement ledgers: round records and convergence verdicts per cluster                                                                                                                                                                    |

## Conventions

- **Append, do not rewrite**, in `friction-log.md` and `ledgers/`. Corrections
  are new entries that point at the entry they correct.
- **Every claim carries evidence**: a path, a commit, a command and its output
  location. A result recorded without its raw artifact is not a result.
- **Dates are absolute** (`2026-11-25`), never "today".
- **Private paths**: cluster files name private specification repositories. See
  decision D1 before copying anything from here into a public repository.

## Standing goal and pipeline state (2026-11-28)

Reframed at the operator's request ("keep this pipeline going"). The goal is the loop of decision S12, run continuously:

> Keep the spec-review pipeline running: every prepared cluster has a saved ChatGPT Pro (`--deep-think`) review; every project batch of findings is confirmed by a fleet session (provisional issues filed up to the bound, the rest listed in the ledger); confirmed findings improve the spec to the ideal design and get a gap plan; then a clean-state re-review of each improved spec is launched, and the loop repeats until a round finds nothing critical.

State at 2026-11-28 12:30 EET (manager window `spec-review` on m4):

- Reviews: `~/spec-review-run` on m4, driver `tools/run_round.py` (4 ChatGPT profiles, 3 workers each), `answers/`, `submission-log.tsv`. 22 of 74 clusters reviewed.
- Batches: `tools/extract_findings.py` then `tools/make_filing_packages.py`, sent with `tools/launch_filing.sh`. Brief: `experiment/filing-briefs/confirm-batch.md`.
- Confirmation sessions (nixos-ci-bare-003): `confirm-ah-b1` (agent-harbor, 11 clusters), `confirm-mc-b1` (metacraft-specs, 7), `confirm-ct-b1` (codetracer-specs, 2). Their reports arrive as `report.md` in `~/spec-review-filing/<slug>` on that host.
- Each cron tick: package newly finished clusters (`make_filing_packages.py --min-clusters 2`), launch a session per new batch, read finished reports and close their windows, and when a project's findings are confirmed and its specs improved, start its clean-state re-review (prompts that mention no earlier round).
- Closing out: run `fleet-campaign close` after `landcheck` for every finished session; remove `~/spec-review-filing/<slug>` on the host after its report is copied back.

Confirmation batches (updated 2026-11-28 14:50 EET): `confirm-mc-b1` (metacraft-specs) and `confirm-ct-b1` (codetracer-specs) reported and were closed; their reports are `experiment/confirm-report-mc-b1.md` and `experiment/confirm-report-ct-b1.md`, their friction notes `experiment/filing-friction-*.md`. `confirm-ah-b1` (agent-harbor, 11 clusters) and `confirm-mdg-b1` (metacraft-dev-guidelines, 3 clusters) failed to start at 14:00 (the Agent Harbor hub at `macbook-2012` did not answer; a direct start hit the host login's usage limit) and were launched again at 14:45 when the hub answered.

## State at 2026-11-29 19:45 EET

Five review rounds are done or nearly done. All numbers come from the submission logs of the run directories
(`~/spec-review-run`, `-r2`, `-r2b`, `-r3`, `-r4`, `-r5`) and the committed confirmation reports.

| Round    | What                                                                            | Attempts | Answers  |
| -------- | ------------------------------------------------------------------------------- | -------- | -------- |
| 1        | 74 first-round clusters (agent-harbor and platform packed from the stale `dev`) | 85       | 74       |
| 2 wave 1 | 30 spec-repo clusters re-packed from the latest text                            | 30       | 29       |
| 2 wave 2 | agent-harbor and platform from `agents`, one cluster split in three             | 35       | 27       |
| 3        | 95 coverage clusters (documents no cluster covered), no primers                 | 99       | 93       |
| 4        | clean-state re-review of the 57 clusters whose specs changed                    | 60       | 57       |
| 5        | clean-state re-review of the 14 clusters changed since round 4                  | 16       | 13 of 14 |

- 325 attempts, 293 answers (9.0 M characters), 0 attempts without `--deep-think`. Median review 13 minutes,
  90th percentile 23. About 10% of attempts hang for an hour with "nothing delivered" and succeed on a retry.
- About 80 confirmation sessions, median 17 minutes, longest 41. Reports: `experiment/confirm-report-*.md`.
- Spec commits audited for a recorded gap: four audits (`~/spec-review-run/reports/gap-audit*.md`), about 85
  commits, 5 weak ones, all fixed by the two gap-fix sessions (`experiment/confirm-report-gap-record-fix*.md`).
- Convergence: the share of clusters whose specs changed since their last review fell from 37% (after round 3)
  to 25% (after round 4). Reprobuild-specs mostly returns "already specified"; agent-harbor and codetracer-specs
  still hold real findings.

Open:

- Round 5: `cov-codetracer-specs-spec-planned-features-s2` is on its retry; batches `r5mc2` and `r5mc3` run.
- 32 commits to the `agents` branch of agent-harbor and platform wait for the consolidated landing
  (`pending-push.md`). Do not delete those clones.
- Four single files over 0.9 M characters are held out of review (list in `~/spec-review-run-r3`, file `too-big.tsv`):
  operator decision pending.
- The <zaharyk@gmail.com> browser profile fails in automated runs (a page dialog) and is unused. Keychain access for
  the other profiles works.
- Host disk: the workstation volume is under the 42 GiB floor (about 17 GiB free), filled by the `repro` caches.

## Closing state, 2026-11-30 01:45 EET

The loop converged at round 9. Counts come from the submission logs of all run directories and the committed
reports in `experiment/`.

| Round  | What                                                                                               | Attempts | Answers |
| ------ | -------------------------------------------------------------------------------------------------- | -------- | ------- |
| 1      | 74 first-round clusters (agent-harbor and platform packed from the stale `dev`)                    | 85       | 74      |
| 2      | 30 spec-repo clusters re-packed from the latest text, then agent-harbor and platform from `agents` | 65       | 56      |
| 3      | 95 coverage clusters, no primers                                                                   | 99       | 93      |
| 4 to 6 | clean-state re-review of the clusters whose specs changed (57, 14, 12)                             | 93       | 83      |
| 7, 8   | the three clusters of 0.9 to 1.2 M characters and the 1.38 M one                                   | 4        | 4       |
| 9      | last clean-state re-review (13)                                                                    | 20       | 13      |

- 366 attempts, 323 answers (9.8 M characters), 0 attempts without `--deep-think`. Median review 11 minutes,
  90th percentile 23. About 12% of attempts hang for an hour with "nothing delivered" and succeed on a retry.
  The <zaharyk@gmail.com> profile never worked in automation (0 of 7).
- 107 timed confirmation sessions, median 17 minutes, 90th percentile 29, longest 58. 99 confirmation reports are
  in `experiment/confirm-report-*.md`; landing, pilot and test reports sit beside them.
- Stopping rule (operator-approved loop S12, rule set by the manager): stop when a round holds fewer than about one
  finding in full per cluster. Round 9 held 0.7 per cluster, and 16 of its findings were "already specified:
  reviewer miss". The clusters that still hold real defects are agent-harbor and codetracer-specs, and one
  back-office cluster (`bod-*`).
- Spec commits audited for a recorded gap: seven audits (`~/spec-review-run/reports/gap-audit*.md`), 116
  commits (`experiment/spec-commit-ledger.md`: 104 OK, 12 weak, none missing), the weak ones fixed by five gap-fix sessions (`experiment/confirm-report-gap-record-fix*.md`).
- Landing: 32 commits held by the landing hold are on `origin/agents` (`pending-push.md`).
- Failing-test pass (operator rule, 2026-11-29): pilots and two further stages added strict expected-failure
  tests in io-mon, the shared-memory set library, reprobuild and the CodeTracer repositories (`experiment/pilot-report-*.md`,
  `test-report-*.md`). The third stage (`experiment/test-report-tests-ct.md`, `test-report-tests-misc.md`) added strict tests in reproos, agent-harbor (three, as a pinned `should_panic`), two Python and NixOS tests in the devops modules, one in nim-shm-lease and the four CodeTracer tests; every test was shown green while the defect stands and red once a disposable mutation removes it.
- The guide for other workspaces is `ah-lib/guides/Spec-Review-Loop.md` (campaign branch, not yet landed).

Open:

- Nothing is running. The campaign's own work is complete.
- The campaign branch `campaign/spec-review-fleet` is local; D1 (publishing the campaign data) is the operator's.
- `bundle-m6@spec-review` and `attach-feature@spec-review` (ask attachments, bundle splitting) stay unregistered
  until independently verified.
- The <zaharyk@gmail.com> browser profile fails in automation (a page dialog).
- Host disk: the workstation volume is far under the 42 GiB floor, filled by the `repro` caches.

### Confirmation by project (clusters batched to a confirmation session, all rounds)

Each cluster was batched at least once; a cluster appears again in a later round when its specs changed and were
reviewed again from a clean state. Each batch confirmed its ten best findings and listed the rest in the ledger.

| Project                                        | Clusters batched, by round                                  |
| ---------------------------------------------- | ----------------------------------------------------------- |
| agent-harbor                                   | 47 (r1 18, r2 wave 2 17, r4 12)                             |
| agent-harbor and platform                      | 58 (r1 8, r2 wave 2 7, r3 33, r4 10)                        |
| codetracer-specs                               | 62 (r1 3, r2 1, r3 34, r4 13, r5 3, r6 1, r7 2, r8 1, r9 4) |
| metacraft-specs                                | 30 (r1 9, r2 7, r3 1, r4 6, r5 3, r6 3, r9 1)               |
| metacraft-dev-guidelines                       | 14 (r1 5, r2 2, r3 1, r4 3, r5 1, r6 1, r9 1)               |
| reprobuild-specs                               | 71 (r1 18, r2 13, r3 15, r4 9, r5 5, r6 5, r7 1, r9 5)      |
| reprobuild-specs and the run-quota library     | 15 (r1 2, r2 2, r3 2, r4 3, r5 2, r6 2, r9 2)               |
| reprobuild and reprobuild-specs                | 11 (r1 5, r2 3, r3 2, r4 1)                                 |
| io-mon                                         | 5 (r1 1, r2 1, r3 3)                                        |
| reprobuild                                     | 2 (r1)                                                      |
| nixos-modules, reprobuild and reprobuild-specs | 2 (r1 1, r3 1)                                              |
| reproos                                        | 2 (r1 1, r3 1)                                              |
| the two shared-memory libraries                | 1 (r1)                                                      |

The last gap record of the campaign (the fifth gap-record session, reprobuild-pm `d921de9c26`) was checked against the remote: the commit
exists and is an ancestor of `latest`.

### Round 10 and the last audit

Round 10 re-reviewed the six clusters whose specs changed in round 9. Its confirmation held few findings (`r10ct`
5 of 10, all duplicates of existing records; `r10rb` 1 in full; `r10rbq` 6 in full), and most others were already
specified. The eighth audit (`experiment/gap-audit-8.md`) covers its six spec commits: five sound, one for the spec
owner. `9bbae6a5` adds a known-gap entry (KG-11) to a ReproOS threat-model spec. The gap is planned (`b8adf766`) and
its test is deferred because the code repository is public. Whether a spec may carry a register of known gaps, or must
describe only the ideal design, is the owner's convention to settle; the campaign rule (ideal design only) and that
register differ.

### Final: the review loop is closed (2026-11-30)

The last confirmation batch, `r10mc` (`bod-privacy-reliability-integration`), held 8 of 10 findings in full, six of
them rediscoveries of records already filed or listed in a ledger, and made one spec commit whose gap record is the open issue
named in its report. That back-office cluster is the one place the loop did not converge: it still turns up
defects each round, which makes it the owner's backlog and not another review round.

Every prepared cluster has a saved `--deep-think` review. Every batch of findings was confirmed by a fleet session,
with provisional issues filed up to the bound and the rest in the ledgers. Spec commits (116 in eight audits, listed one per row in `experiment/spec-commit-ledger.md`)
carry a recorded gap or the evidence that none is needed, except where noted for the owner (`9bbae6a5`). The
recurring monitor and pipeline-tick jobs of the manager session are deleted; nothing in the campaign is running.

### Round 11 and the verdict on the stopping rule (2026-11-30)

Round 11 re-reviewed the six clusters where round 10 made spec commits. Held in full, per batch: `r11ct` 3,
`r11mc` 4, `r11rbq` 6, `r11rb` 1 (14 in all, 2.3 per cluster); held in part 1, 3, 2, 1; rejected 6, 3, 2, 7; spec
commits 3, 2, 1, 2.

The stopping rule set during the run was "fewer than about one finding in full per cluster". Round 11 does not meet it.
What does hold is a softer observation, and it is a different criterion: most of the held findings are rediscoveries of
records already filed (`r11ct` 0 of 10 new above the bar, `r11mc` 1 new), and the number of defects new to the tracker
has fallen to about one per batch. The loop has reached diminishing returns; it has not reached zero. Another round
would re-review the eight spec commits of round 11 and would cost about four hours of reviewer time; whether to run it
is the operator's decision. The campaign stops here by that decision rule, not by the original threshold.
