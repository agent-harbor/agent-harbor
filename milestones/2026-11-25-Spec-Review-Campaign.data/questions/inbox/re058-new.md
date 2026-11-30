# New questions (confirm-re058)

## new:1 — Is M-FW-3 (MCR migration onto nim-stackable-hooks) still the plan?

- Project: reprobuild-pm (plan `milestones/MacOS-Monitoring-Adversarial-Hardening.milestones.org` M-FW-3), nim-stackable-hooks (`docs/mfw3-mcr-migration-blockers.md`), MCR (`codetracer-native-recorder`).
- Record: `metacraft-labs/reprobuild-pm` `issues/2026-11-29-m-fw-3-is-marked-done-but-the-mcr-migration-it-reports-never-landed-on-the-recorders-mainline.md` (open, commit `226687f6`, on `latest`; its § Decision needed holds the options below).
- Finding: r3io F1, cluster `cov-nim-stackable-hooks-misc` (candidate title begins "post migration recordings of the same workloads …").

**Question.** M-FW-3 is marked DONE, but the MCR commits that migrate MCR onto the shared helpers exist only on the side branch `migrate-to-self-hosted-runners`, and since 2026-06-30 MCR has changed the same mechanisms, for example the clone trampoline's register contract. Should the migration be re-opened and redone against today's MCR, or should the MCR half be retired so that MCR keeps its own copies?

**Options.**

1. **Re-open M-FW-3 and land the migration.** Port MCR's later fixes into nim-stackable-hooks first (e.g. the clone `%rbx` exit, r3io F5), redo the migration against today's MCR, and run the plan's acceptance suites, including NT-detour on Windows.
2. **Retire the MCR half.** The helpers stay as a library for io-mon (M-FW-4) and other consumers. The plan records that MCR keeps its own copies and why, and the status document stops claiming delegation.

Either way, the plan's M-FW-3 status and `docs/mfw3-mcr-migration-blockers.md` change to match.

**The report** (`reports/r3io/report.md`, § "What only a live run or an operator decision can settle"):

> **Operator decision (F1):** re-open M-FW-3 and redo the migration against today's MCR, or retire the MCR half and keep the helpers for io-mon (M-FW-4). The plan's acceptance suites, including NT-detour on Windows, have never run on migrated code.

and § Stage E:

> None made. … The right text depends on the owner's answer to the question in the F1 record.
