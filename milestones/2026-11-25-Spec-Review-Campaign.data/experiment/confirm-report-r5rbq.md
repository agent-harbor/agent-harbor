<!-- cspell:disable -->

<!-- cspell:disable -->

# Filing report, batch r5rbq (reprobuild-specs + runquota), 2026-11-29

> Manager-only. It names private paths. Do not paste it into a public tracker.

STAGE A DONE · STAGE B DONE · STAGE C DONE · STAGE D DONE · STAGE E DONE (3 spec commits) · STAGE F DONE

## Preflight

- **Owner and tracker.** All `spec/...` documents are in reprobuild-pm (private, formerly reprobuild-specs, mainline `latest`, direct push, my permission ADMIN). `docs/database.md` and `benchmarks/reports/M1-socket-baseline.md` are in runquota (public, mainline `dev`, agents land on `agents`). Following `reprobuild-pm/AGENTS.md` and the precedent, every record goes in **reprobuild-pm `issues/`**. Nothing was written to runquota.
- **Clones.** Fresh `--filter=blob:none` clones, full history (`is-shallow-repository` = `false`): one pair for me, one pair per checker slot (removed afterwards). `git push --dry-run` accepted.
- **Drift.** The review read reprobuild-pm `b5de3204` and runquota `agents` `e7c5c270`. `git diff --stat` from those to the heads I checked at (reprobuild-pm `59e21194`, later `80e1b0f4`; runquota `agents` `de99e3b`) is empty for every cited file.
- **Record format.** The tracker's Markdown with a header table (not `.org`, so `ah lint` does not apply). `markdownlint-cli2` reports no error in any file I touched (57 pre-existing errors elsewhere); `typos` exit 0.
- **Bound.** The tracker held **38** provisional records naming RunQuota before this batch, above 10. So no new provisional record was filed; the two new records are measured by comparison and filed as `open`.
- **Search.** For each finding: grep of live `issues/` on its terms and cited sections; deleted issue names (`git log --no-renames --diff-filter=D --name-only -- issues/`); the RunQuota milestone files.

## Counts

|                                                  |                                                                                                                                                                                                                           |
| ------------------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Checked                                          | 10 (one fresh checker per finding, two at a time, each in its own working copy, given only the finding's text)                                                                                                            |
| Holds                                            | 2 (C1, P4)                                                                                                                                                                                                                |
| Holds in part                                    | 8 (C2, O1, O2, O3, O4, O5, P3, P5)                                                                                                                                                                                        |
| Does not hold                                    | 0                                                                                                                                                                                                                         |
| Already specified: reviewer miss                 | 0 as a whole verdict. Parts were: C2 (fix already in code), O4 (safe default and ext redaction already required by the spec)                                                                                              |
| Already specified: spec lags code                | 0 as a whole verdict. One side finding of O5 was (CPU/IO columns sentence), fixed in `683e96c1`                                                                                                                           |
| Duplicates of existing records                   | 7: C1 → daemon restart; O2, O5 → end-of-run seal; O3 → cross-user read; P3 → process-tree release + granted sub-leases; P4 → RQE-M17 Open item (noted in the process-tree record). O1's crash half is the seal record too |
| Filed as provisional                             | 0 (bound exceeded)                                                                                                                                                                                                        |
| Filed and moved to open (measured by comparison) | 2 (O1's clean-close half, O4's extension-text half)                                                                                                                                                                       |
| Specs changed                                    | 3 commits                                                                                                                                                                                                                 |
| Plans filed                                      | 0 milestones; the 2 open records are the gap records                                                                                                                                                                      |
| Waiting in the ledger                            | 1 (P5)                                                                                                                                                                                                                    |

**Precision.** Held plus held in part, divided by checked: 10/10 = 1.00. Full holds alone: 2/10. Counting only findings that produced something the tracker did not already have (new record, spec change or ledger entry): 4/10 (C2, O1, O4, P5). Every checker lowered the severity: both CRITICALs became Medium (C1) and Low (C2); HIGHs became High (O1, O3, O5) or Medium/Low.

## Verdicts (full quotes in `checks.json`)

- **C1, restart under live leases: holds, duplicate** (Medium). Crash-Recovery: "what a restarted daemon does about leases still running from before the restart ... is undecided"; ledger starts at `nextLeaseId: 1'u64` on agents and dev. The record already lists the review's fix as options 1 and 2.
- **C2, daemon dies on connect-and-close before Hello: holds in part** (Low). The defect is fixed: runquota `fc6b698` (2026-08-26) is on dev and agents, with `t_connection_failure_does_not_stop_the_daemon.nim`. What held: the spec stated no rule that a transport failure is local to its connection, and the M1 report still says "Not fixed here".
- **O1, daemon-side loss never reaches the columns: holds in part.** Code writes `ccComplete` and 0 drops on every daemon-path run and execution row. The spec already stated the rule and admitted the gap. The review's sequence-boundary protocol goes beyond the spec. The gap had no owner except a status paragraph inside the spec, and the seal record excludes it, so it got a new record.
- **O2, no finalization contract for one-way observations: holds in part, duplicate** of the seal record. Not holding: the client need not learn of a loss; execution rows come from the acknowledged `LeaseFinished`.
- **O3, `--all-users` without authorization: holds in part, duplicate** of the cross-user record (owner decision A/B/C). Not holding: `QueryPressure` and the estimate path.
- **P3, orphan release by one pid: holds in part, duplicate** of two records. The trigger order is wrong (the supervisor must die first).
- **O4, export redaction: holds in part.** `activeCategories(rpDefault)` has no `rcExtension` and runquota `docs/database.md` presents that as the design, against §Redaction's "MUST resolve the same way". Not holding: the spec already requires all this (the part the review called a spec gap is a reviewer miss); the "unqualified default" sentence is in the spec, not the doc; no CLI export exists yet. Keyed digests would be a new requirement.
- **P4, forwarder death releases container leases: holds, duplicate** (Medium). It is gap (2) of RQE-M17, measured 2026-11-17 and planned in the RunQuota-Everywhere milestone's Open line. What it adds: the spec contradicts itself ("lives as long as the device and so as long as the container the child cannot outlive").
- **O5, run lifecycle undefined: holds in part, duplicate** of the seal record. What it adds: `open` comes only from in-memory sessions, and the spec says "one row per tool invocation" while the code writes one per session. An in-place state machine would break OS-3.
- **P5, lost-response semantics: holds in part, ledger** (Low). The trigger does not hold: §Sessions releases granted-but-not-started leases on connection loss. What held: request_id uniqueness is unstated, and so is close-on-abandon for mutating requests.

## Commits (reprobuild-pm `latest`, pushed; `git rev-parse HEAD origin/latest` = `4f635cb9` both; no rebase was needed, so the hashes are final)

| Commit     | Change                                                                                                                                                                                                                                                               | Gap record (Stage E)                                                                                                                                                                                                                                                                                                                    |
| ---------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `8e3cffb9` | spec(RunQuota-Protocol) § Encoding: a transport failure, before or after `Hello`, ends one connection only; the daemon MUST keep serving every other session; names the regression test (C2)                                                                         | None needed. The code already matches on `dev` and `agents`: `fc6b698` (`git merge-base --is-ancestor fc6b698 origin/dev` succeeds), `connectionWorker`'s `except CatchableError`, test `tests/integration/t_connection_failure_does_not_stop_the_daemon.nim` on both branches                                                          |
| `683e96c1` | spec(RunQuota-Observation-Store) `executions`: CPU and IO byte columns come from the optional trailing block of `LeaseFinished`; the stale "NULL until M13 extends the protocol" is gone (O5 side finding, spec lags code)                                           | None needed on `agents`: `runquota_daemon.nim` 4496-4502 (`finish.totals.known` → `cpuUserMillis`/`cpuSysMillis`) and 4534-4539 (`finish.sizing.io` → `ioReadBytes`/`ioWriteBytes`). `dev` still stores `none` for CPU (`runquota_daemon.nim:2294`); it reaches `dev` through the ordinary agents→dev promotion of RQE-M10/RQE-M16 work |
| `2a58800d` | spec(RunQuota-Observation-Store): the history paragraph "With a daemon, this half is not recorded as built ..." leaves § Capture completeness. The Implementation Status "Socket write path" row goes ☑ → ⚠, says what keeps the ⚠, and links the new record (O1) | `issues/2026-11-29-a-daemon-backed-run-is-stored-complete-with-zero-drops-whatever-the-daemon-lost.md` (`07cacf20`)                                                                                                                                                                                                                     |
| `07cacf20` | New record, **open**: a daemon-backed run is stored complete with zero drops (O1, O2 clean-close half). Evidence: `git grep` over the daemon on agents and dev                                                                                                       | —                                                                                                                                                                                                                                                                                                                                       |
| `e0f6f67f` | New record, **open**: a `default` export leaves extension text intact, which the store spec forbids (O4). Evidence: `activeCategories` on agents and dev, and the `docs/database.md` table                                                                           | — (it is itself the gap record; no spec change needed, because the spec already describes the ideal)                                                                                                                                                                                                                                    |
| `4f635cb9` | Dated evidence entries in five records: daemon restart (C1), end-of-run seal (O2, O5), cross-user read (O3), process-tree release (P3, P4), granted sub-leases (P3)                                                                                                  | —                                                                                                                                                                                                                                                                                                                                       |

Every commit is path-limited, has a multiline Conventional Commits message and carries no trailer. No hooks are installed in a plain clone, and nothing was bypassed. No spec status line was touched.

## pending push to agents

None. No product repository was changed. The HOLD on agent-harbor/platform `agents` was not affected.

## Proposed amendments (not made)

1. **Protocol § Supervisor-Lost Orphan Policy, RQE-M17 paragraph (P4).** This sentence contradicts gap (2) in the same section and the 2026-11-17 measurement: "the peer is the device's forwarder on the host, which lives as long as the device and so as long as the container the child cannot outlive". The daemon's code comment says the same. The ideal-design fix is to hold the reservation until the container's lifecycle shows the child is gone. That is a design choice (which evidence, which signal), so I did not write it. The process-tree record now notes that its fix should remove the claim.
2. **Protocol § Encoding / Pipelining (P5).** One sentence each: `request_id` is unique among a connection's in-flight requests; a client that stops waiting for the answer to a request closes the connection, and §Sessions then settles the outcome. The Nim client does both. I did not confirm that it closes on _every_ abandoned request kind, so I did not make the edit.
3. **runquota `benchmarks/reports/M1-socket-baseline.md` (public) and the `waitForSocket` comment in `benchmarks/lib/runquota_m1_bench.nim`** still say "Not fixed here" about the fix that landed in `fc6b698`. A report is a dated measurement, so I left it. A one-line forward pointer would stop the next reviewer re-finding it. It would be a docs-only commit to runquota `agents`.
4. **runquota `docs/database.md` § Export and redaction (public)** needs the `default` tick for ext text once the code changes. The new record O4 says so.
5. **`spec/RunQuota-Repository-Layout.md`** names `runquota_client/reconnect.nim`, `pipeline.nim`, `candidates.nim` and a daemon `sessions.nim`. None of them exist on runquota `agents` (P5 checker's side finding, not verified by me beyond the checker's listing).
6. **Observation-Store Implementation Status, "Redaction policy for export" row.** It could also name the ext-text gap and link `e0f6f67f`'s record, the way I did for the socket write path. I left it because the row is about to change with the unqualified-default fix the milestone plans.

## What only a live run or an operator decision can settle

- **C1:** the owner decision in the daemon-restart record (AdoptLease vs durable records).
- **O3:** the owner decision A/B/C in the cross-user record.
- **P4:** what evidence ends a container lease (cgroup population, an incus event, or accept the gap). This is an operator design call.
- **O4:** whether exported tokens must be keyed (a new requirement).
- **O1, O4 records:** both are `open` by comparison. Each owes the integration test written in its Confirmation section, in runquota.
- **P5 (ledger):** a raw-RQSP integration test (plan in `ledger-waiting.json`). Filing waits on the bound.
- **Operator question:** does an Implementation Status table with gap notes count as "the spec recording what is missing today"? I kept the table, which the SDD guide sanctions, and removed only the narrative from the normative section (friction note 4).

## Files

`checks.json` (10 verdicts with quotes), `ledger-waiting.json` (P5), `friction-notes-r5rbq.md` (5 notes). My tracker clone remains in the session scratchpad (`work/main`); the checkers' copies were removed.
