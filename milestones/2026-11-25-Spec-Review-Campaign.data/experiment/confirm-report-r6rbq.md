<!-- cspell:disable -->

# Filing report: batch r6rbq (reprobuild-specs+runquota)

> **Manager-only document. It names private paths and a private tracker. Do not paste it into any public tracker, commit message or document.**

STAGE A DONE · STAGE B DONE · STAGE C DONE · STAGE D DONE · STAGE E DONE (no spec edit) · STAGE F DONE

## Placement (Stage A)

- All ten findings are about `reprobuild-specs` documents (`spec/`, `Measurements/`). That repository is `reprobuild-pm` (renamed 2026-10-02, `~/m/repos/reprobuild-pm.toml`), which is **private** (`gh repo view`: PRIVATE, ADMIN). Records go in `reprobuild-pm/issues/` as Markdown with a header table, as in `precedent/filing-report-reprobuild.md`. Mainline `latest`, direct fast-forward push, no managed hooks in the fresh clone.
- runquota (`metacraft-labs/runquota`) is **public**. It was read and nothing was written to it. The O3 exploit stays in the private record.
- Fresh full-history clones (`--filter=blob:none`, `is-shallow-repository` false), three of each repository: one working copy for me and one for each of the two checkers. Read at reprobuild-pm `latest` `7155ab63` (rebased onto `c90feac4` before the push) and runquota `agents` `4019add1` / `dev` `3fc2f258`.
- Archive search: live `issues/` grep, the deleted-path ledger, and `git log --grep` over `issues/`. The pickaxe could not finish in the partial clone (friction note).

## Counts

|                                                    | n                                                                           |
| -------------------------------------------------- | --------------------------------------------------------------------------- |
| Checked                                            | 10                                                                          |
| Holds                                              | 2 (O3, O4)                                                                  |
| Holds in part                                      | 5 (O1, O2, P4, P5; O5 below the bar)                                        |
| Rejected                                           | 3 (P1 already fixed; P2 already specified: reviewer miss; P3 does not hold) |
| Duplicates (evidence added to the existing record) | 5 (O1, O2, O4, P4, P5)                                                      |
| Filed as provisional                               | 0                                                                           |
| Filed and moved to open (measured)                 | 1 (O3, `open (awaiting decision)`)                                          |
| Specs changed                                      | 0                                                                           |
| Plans filed                                        | 0                                                                           |
| Waiting in the ledger                              | 0 (`ledger-waiting.json` is empty)                                          |

Precision: held, including in part, over checked = 7/10 = 0.70. Held and above the bar = 6/10 = 0.60. Held as written = 2/10 = 0.20. New defects not already on file: 1/10 (O3).

The bound: the tracker already held 26 `provisional` RunQuota records before this batch, above the 10 allowed. Only O3 was new, and it was filed because it was measured (`open`), not as an unconfirmed record.

## Verdicts (`checks.json` has the quotes)

- **O1** (complete with zero drops): holds in part, Medium. Duplicate of `2026-11-29-a-daemon-backed-run-is-stored-complete-with-zero-drops-whatever-the-daemon-lost.md` (open). The spec already states the rule end to end; the review's accounting protocol and `pending` state go beyond it.
- **P1** (disconnect before Hello crashes the daemon): already fixed. I measured it myself. `runquotad` 0.1.3 with a private socket stayed alive after 1, then 50, connections that closed before `Hello` (a bare close, a 2-byte partial frame, `SHUT_WR`). Log: "runquota connection ended before Hello ... counted as connections_failed". The fix is in runquota `a6f3adc` / `37cdf5e`, tested by `tests/integration/t_connection_failure_does_not_stop_the_daemon.nim`. The finding read `Measurements/RunQuota-Socket-Baseline-M1.md`, a dated study report ("It is not fixed here"), which I did not edit (friction note).
- **O2** (partial non-blocking frame write): holds in part, GAP Medium. Duplicate of `2026-11-29-an-observation-send-must-not-block-...` (provisional). Today's client does a blocking full write, so no frame prefix is ever left behind.
- **P2** (client estimate defeats memory accounting): already specified: reviewer miss. Protocol §"Security And Trust" says: "RunQuota is not a security sandbox. A client can lie about its intended resource usage ...". The reservation is equally client-controlled. Zero-estimate semantics are already open in `2026-11-16-runquota-effective-memory-details-...` item 3.
- **O3** (extension ladder runs client SQL): holds, then measured. Filed `open (awaiting decision)`, DESIGN Medium (capture is off by default). The reader said High, but on the mistaken belief that capture is on by default.
- **P3** (CPU resize trusts client width): does not hold. The charge is max(target, current), so a low report frees nothing while the target stands, and narrowing never goes below the grant.
- **O4** (cross-user `QuerySizing`): holds, CONTRADICTION High. Duplicate of `2026-11-12-other-users-executions-are-readable-...`, whose host-scope part awaits an owner decision.
- **P4** (Incus forwarder releases leases of live children): holds in part, Medium. Already RQE-M17 gap (2) and measured. Duplicate of `2026-11-29-a-supervisor-lost-lease-is-released-when-its-root-process-exits-...`.
- **O5** (replay with zero duration, `after` offsets): holds in part, below the bar. Both replays already guard d = 0 and d' = 0 the same way. The readiness half contradicts the schema's own definition of `after`.
- **P5** (daemon restart discards reservations): holds in part, GAP Medium. Duplicate of `2026-11-12-restarting-the-daemon-under-live-builds-...`, which awaits an owner decision.

## Commits (reprobuild-pm `latest`, pushed; `git ls-remote` = `9865c0f9`)

| Commit     | What                                                                                                                                                             |
| ---------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `28ac1fa9` | `issues/2026-11-29-an-extension-declarations-migration-ladder-runs-any-client-sql-with-the-daemons-rights-on-the-store.md`, new, `open (awaiting decision)` (O3) |
| `9865c0f9` | One dated evidence entry each in the O1, O2, O4, P4 and P5 records                                                                                               |

`markdownlint-cli2` (through `nix shell nixpkgs#markdownlint-cli2`) reported nothing for the six touched files.

## O3 demonstration (Stage D)

Run on Linux 6.18.55 against the installed `runquotad` 0.1.3, with a private socket in `mktemp -d /tmp/rqx.XXXXXX` and flags `--measurement capture=on --host-identity-file $D/host-id`. A Python RQSP client sent `Hello`, `RegisterSession`, then `DeclareExtension`:

- Control: a well-formed `ext_ctl` declaration was answered `accepted=1 outcome=created`.
- Hostile: the step was `commit; drop trigger executions_immutable; attach database '$D/planted.db' as p; create table p.planted (x); insert ...; detach database p; begin;`. It was answered `accepted=0 outcome=refused-shape`. Even so, `executions_immutable` was gone from the store, and `planted.db` existed and held the client's row.

The command, the output and the client are in the record. The code path was read at `agents` `4019add1` and matches. It was not rebuilt and re-run there. Both daemons I started were killed by PID after I confirmed they were mine.

## Stage E: no spec edit, proposed amendments

Every spec change below needs either an owner decision or a reviewer's agreement, so none was made:

1. **O3**, Observation-Store §"SQLite in process", "Bound values on the per-build paths", and §"Domain Extensions". The sentence that files the ladder under "SQL RunQuota composes itself" is wrong as the code stands. Once the owner picks among A (declarative schema), B (authorizer) and C (declaring principal), the rule belongs in §"Domain Extensions" (what a declaration may contain and who may send one), and §"SQLite in process" points to it. Gap record: the O3 issue itself, which lists what each option changes. No milestone exists yet.
2. **O5**, Observation-Store §"The replay, exactly", steps 5 and 8. State the guards the code already applies: with d = 0, memory samples are skipped and the execution is instantaneous; with d' = 0, the write rate is unknown. Below the bar. Gap record: none needed. `sizing_replay.nim` (`agents` `4019add1`) and `scripts/sizing-replay.mjs` already behave this way, so this is a correction for whoever owns the document.
3. **P4**, Protocol §"Supervisor-Lost Orphan Policy", RQE-M17 amendment. The sentence saying the forwarder "lives as long as the device and so as long as the container the child cannot outlive" is contradicted by gap (2) in the same section. Drop it when RQE-M17 gap (2) is addressed. Gap record: `milestones/2026-11-06-RunQuota-Everywhere.milestones.org` RQE-M17 "Open (not covered)".

## What only a live run or an operator can settle

- **O3**: the owner's choice among A, B and C. A two-account run on a provisioned host (`runquota` group) to show the cross-user reach, which here is inferred. A rerun of the probe against a build of runquota `agents`. Also: should the exploit-shaped regression test stay out of public runquota until the fix ships? The record says yes.
- **O4, P5**: owner decisions already pending in those records.
- **P1**: whether `Measurements/` reports are normative and should get a forward pointer.

## Cleanup

Scratch clones and probe files are under the session scratchpad. The three probe directories (`/tmp/rqp.Ore4t1`, `/tmp/rqx.MKHUFe`, `/tmp/rqx.amaP62`) were removed, one deletion per call. No daemon of mine is still running. Nothing was written to runquota.
