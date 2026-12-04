<!-- cspell:disable -->

# gapfix2 report (2026-11-29)

No spec was edited. Each record was pushed fast-forward to `latest` of its spec repository, from a
fresh clone under `work/`, rebased on `origin/latest` just before the push. The clones had no hooks
installed, so no hook ran, and `--no-verify` was not used. No attribution trailers. No product
repository, agent-harbor or platform was touched.

## 1. metacraft-pm `fb3bbce` (partner-finance.md; r4mc)

**Record:** `metacraft-pm` `infrastructure/back-office-database.milestones.org`, BOD-M15b
"Outstanding Tasks": new task "Prove the rail executor never re-sends a call whose result is
unknown…". Commit **`6aac64a`** on `latest`.

What the check found: the rail adapter is not built anywhere. In metacraft-web `agents` @ `3ee6794`,
`apps/back-office/src/entrypoints/executor.nim` refuses to start (`usNotImplemented`, "lands in
BOA-M8"), and `backoffice_private/executor/` holds only `credentials.nim`, with no rail client.
`dev`, `main` and the other branches have no executor at all. So no code re-sends past `unknown`
today, and none conforms yet either. The database half is built
(`uq_payout_execution_attempts_one_live_or_paid`, `test_unknown_outcome_blocks_a_second_attempt`).
The old gap record named BOD-M15b's dispatch-journal task, which covers restores, not this rule.
BOA-M8 (metacraft-web `specs/Public/BackOffice-Production.milestones.org`), which builds the
executor, says only "records each attempt before the rail call". The new task states the rule,
cites both spec passages and sets a test against a keyless rail stub that receives exactly one
call. Not done: the same deliverable was not added to BOA-M8 in metacraft-web, because that is a
product repository. Its owner may want to mirror it there.

Not run: `just check-spelling` (`typos` is not installed). `just check-editing-residue` passed.

## 2. codetracer-pm / codetracer-trace-format-spec `072fc210` (ctfs-3; r5ct)

**Record:** `codetracer-trace-format-spec`
`issues/2026-11-29-a-writer-holds-every-step-id-in-memory-until-close-and-nothing-bounds-it.md`,
status `provisional (awaiting decision)`, kind gap, severity medium. Commit **`2db4056`** on
`latest`.

What the check found: the code does not bound writer memory. Both writers keep every step id as an
8-byte integer until close. In `codetracer-trace-format-nim` (`agents` `2eb2094` = `dev` `cf86366`
for the file), `StepMapBuilder.byPath` is a `Table[uint64, Table[uint32, seq[int64]]]`. In
`codetracer-trace-format` (`agents` `47fdf93` = `dev` `985dc23`), `StepMapBuilder.by_path` is a
`BTreeMap<…, Vec<u64>>`. This matches §9.12's O(steps), and `ctfs-container.md` §6 rule 4 makes
`step-map.ns` a close-time member. Neither document bounds a writer's memory or records O(steps) as
an accepted cost.

I filed it in the format spec repository because it owns the container rule and the `step-map.ns`
format. codetracer-pm §9.12 is cited under Related, with no second file. The r5ct report and its
`ledger-waiting.json` were not found on this host, so the record is grounded only in the spec text
and code quoted above. The memory figure is computed from the types, not measured. The record's
Confirmation section sets the measurement.

## 3. reprobuild-pm `2cdccf65` (Remix; r5rb f3)

**Record:** `reprobuild-pm` `milestones/ReproOS-Remix-Protocol-And-Registry.milestones.org`, M6
Deliverables: new item "Derive the install lock's `dependencies` when the lock is written … refuse a
built result whose set differs … with each differing package named". Commit **`22b284e5e`** on
`latest`.

What the check found: none of this is implemented. At reprobuild `agents` `c20ee06ea`,
`InstallLockW` (`libs/repro_remix/src/repro_remix/install.nim`) has only `members`, `composition`,
`baseLock` and `policyCheckpoint`. There is no built state, no build record and no derived
dependency set. The deliverable records that starting state and the regression test the closed
record proposed. `typos` (through `tools/run_with_dev_shell_tools.sh`) and
`check_no_committed_binaries.sh` passed on the change.
