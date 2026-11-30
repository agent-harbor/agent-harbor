<!-- cspell:disable -->

# Stage 2 report: strict expected-failure tests in reprobuild (2026-11-29)

Session `tests-rb`, manager `spec-review`. Host nixos-ci-bare-003, Linux 6.18.55 x86_64.
Repository: reprobuild (public, checked unauthenticated: HTTP 200). Records: reprobuild-pm
(private, 404). reproos is public (200).

## Summary

| Census row                                             | Owner of the test                                              | Outcome                                                                                                                                                         |
| ------------------------------------------------------ | -------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| rbx-b5 9, fallback boot confirms the failed generation | reprobuild                                                     | **test landed**, strict expected failure, fails for the stated reason (see below)                                                                               |
| rbx-b5 7, installer discards its hardware probe        | reprobuild (`apps/reproos-installer`, C++/Qt6)                 | `no test: the passing behaviour waits on the owner's decision A (three options with different correct hardware.nim contents; option 3 keeps today's behaviour)` |
| io-b1 F1, F2, F3, F4, F8, F9, F10                      | io-mon                                                         | not mine: io-mon (pilot-io)                                                                                                                                     |
| nsg-b1 F1, F2, F3                                      | nim-shm-gset                                                   | not mine: nim-shm-gset (pilot-nsg)                                                                                                                              |
| nsg-b1 F4, F5, reaper and registrar                    | nim-shm-lease (`arbiter.nim`, `reclaim.nim`; macOS arm64 only) | not mine: the records name nim-shm-lease `dev` and a test beside `tests/test_shm_lease_reclaim.nim`                                                             |
| ros-b1 F1, Incus image generation hash                 | reproos (Python, `tests/test_incus_publication.py`)            | not mine: reproos                                                                                                                                               |

So **one** of the 15 reprobuild-pm TESTABLE rows has a test that belongs in reprobuild and can be
written now. The cap of 8 was not reached. The census had rbx-b5 7 as "owner not stated". Its
record names `apps/reproos-installer/src/installer_state.cpp`, so the owner is reprobuild, but the
record blocks the test on a decision. nsg-b1 F4/F5 are "not stated" in the census; their records
name nim-shm-lease.

## The marker

- **reprobuild's existing "xfail" is not a strict marker, so I did not use it.** The CodeTracer
  Nim fork's `std/unittest`, which the suite builds with on Linux and macOS, accepts
  `test "name", xfail = "reason":`. The fork's own docs say the option "mean[s] nothing to
  `unittest` itself": a failing case still fails the run. `tools/test-runner/repro_test_runner.nim`
  (`historyStatus`, ~l. 3867) only relabels the history row, `fail` → `xfail` and `pass` → `xpass`,
  and `repro_test_stats` counts `xpass` as a pass. Nothing turns red when the defect goes. No test
  in the tree sets it (`xfail` is `null` in every catalog row).
- **What I used: a port of nim-shm-gset's marker,** `tests/expected_failure.nim`
  (`expectedFailure "<name>": body`, `checkFixed cond`, `reportExpectedFailures()`). Its semantics
  are unchanged: ordinary `check`s are the fixture; the case is `[OK] EXPECTED FAILURE: …` only
  when the fixture held and some `checkFixed` failed; when every `checkFixed` holds it FAILS with
  `UNEXPECTED PASS`. **There is one port difference.** The fork's `test` passes the body
  `testStatusIMPL` as a `ptr TestStatus`, while stock unittest makes it a variable. Copied
  verbatim, the nsg marker does not compile under the fork. A `currentStatus` template reads
  either form. The header also says not to add the fork's `xfail =` option as well, because the
  runner would then record the green expected-failure case as `xpass`.
- **Self-test** (scratch, not committed), with cases still broken / fixed now / fixture broken.
  Under the fork Nim 2.3.1 and under stock Nim 2.2.4 (the Windows lane's kind) the results were
  identical: `[OK] EXPECTED FAILURE`, then `[FAILED]` + `UNEXPECTED PASS`, then `[FAILED]` +
  `Check failed`.
- **Runner protocol:** `--list-json` lists both cases (`xfail: null`), and each case run through
  `--entrypoint=tests --run-exact=<name>` exits 0 at head. Every case runs in its own process, so
  the marker's globals are per case.
- **A host that cannot run it:** I used the repo's convention from
  `t_a_tool_reached_through_run_is_an_input.nim`, `skip(reason)` via `reasoned_skip`, when the
  host is not Linux or refuses an unprivileged bind mount over `/proc/cmdline`. The marker reports
  such a case as skipped, as any other. That is the platform guard, not a skipped expected failure.
  On this host it runs.

## rbx-b5 9: a fallback boot to the previous generation confirms the generation that failed

- **Test:** `libs/repro_system_apply/tests/t_b3_fallback_boot_does_not_confirm.nim`, suite
  "a fallback boot and the staged generation (B2 atomic boot)", with:
  - `EXPECTED FAILURE: a fallback boot of the previous generation does not confirm the staged one`
  - control `a boot of the staged generation confirms it`
- **Commit:** COMMIT_PLACEHOLDER
- **Shape:** the case drives the real `reproos-rebuild` CLI, which the test compiles once from
  the tree with the compiler that built it.
  1. `apply` the sample config, then `confirm` on a simulated boot of generation 1.
  2. `apply` B3's service-only config: generation 2 is staged. Fixture checks: `staged-next=2`;
     the written `grub.cfg` has `set default="reproos-gen-2"` and `set fallback="reproos-boot-prev"`;
     the boot-prev entry's kernel is under `generations/1/boot`.
  3. **Simulated boot:** `unshare -Urm`, `mount --bind <file> /proc/cmdline`, where the file holds
     what GRUB passes for the booted entry, `BOOT_IMAGE=<kernel> <args>`, taken from that entry's
     `linux` line in the generated menu. Then `reproos-rebuild confirm --state-dir …`, exactly the
     unit's `ExecStart`. Fixture check: `/proc/cmdline` inside read back as intended.
  4. `checkFixed currentGeneration(ws) == 1`. This is milestone B2's property and nothing more.
     It does not encode the record's proposed "mark the attempt failed" detail, and it does not
     check confirm's exit code.
  - The channel is neutral about the fix: if the fix adds a generation marker to the menu entry,
    the test reads it from the menu. A fix that uses a channel other than the kernel command line
    extends step 3, not the assertion (this is written in the test header).
- **Command** (inside `nix develop`, Nim 2.3.1 fork `nim-fork-2.3.1-codetracer`):
  `nim c -r --hints:off --warnings:off libs/repro_system_apply/tests/t_b3_fallback_boot_does_not_confirm.nim`
- **Failing output** at reprobuild `agents` `7b82a1986` + the commit:

  ```
  [Suite] a fallback boot and the staged generation (B2 atomic boot)
    boot of generation 2: exit=0 current=2 staged-next=
    [OK] a boot of the staged generation confirms it
    boot-prev boot of generation 1: exit=0 current=2 staged-next=
      [DEFECT STILL PRESENT] t_b3_fallback_boot_does_not_confirm.nim(259): currentGeneration(ws) == 1
    [OK] EXPECTED FAILURE: a fallback boot of the previous generation does not confirm the staged one

  [EXPECTED-FAILURE] 1 known defect(s) are still present; ...
  ```

- **Not vacuous:** I ran it against a disposable worktree in which `confirmStagedGeneration`
  promotes only when `/proc/cmdline` contains `/generations/<n>/boot/`. The patch is
  `/tmp/claude-1013/-home-zahary-spec-review-filing-tests-rb/c3ec3fe4-f486-4eac-8c30-7ee5fa2d8bf9/scratchpad/mutRbx9.patch`.
  The case went `[FAILED]` with `UNEXPECTED PASS`, and the control stayed `[OK]`.
- **That run also caught a fixture of mine.** Step 1's confirm had run on the host's real
  `/proc/cmdline`, which a correct fix refuses. The fixture `check` turned it red: red, not a
  false expected failure. Step 1 is now itself a simulated boot of generation 1.
- **Not covered:** a real QEMU boot through GRUB's `fallback` (NEEDS-INFRA). A boot through a
  firmware/loader channel other than the kernel command line.
- **Suite artifacts** were regenerated in the same commit (`just regen-suite-artifacts`):
  `repro_tests.nim`, `scripts/reprobuild-suite-static-case-counts.tsv` and
  `benchmarks/reports/reprobuild-suite-m0-inventory-sources.json`; the shape-parity TSV was
  unchanged.
  - The static count baseline records **1** case for the file, because it is a source-text scan
    that, by its own header, "cannot expand wrapper templates". The binary lists 2.
  - The inventory classifies the file `graph-fixture`, because it compiles a helper.
- **Record:** not updated in this stage (the brief asks for the test and this report). The
  record's Confirmation still says "The adversarial test is not yet in the reprobuild suite"; it
  should now name the path and commit above.

LANDING_PLACEHOLDER

## NEEDS-INFRA rows, left alone

| Row                                                                   | Why                                                                                                 |
| --------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------- |
| nmx-b1 3, destructive gate harnesses reuse instance names             | two concurrent `run-hyperv-m69-system.ps1` / `run-wsl-m69-posix.ps1` runs on a Windows Hyper-V host |
| rbx-b5 1, installer erases the disk before the configuration resolves | an installer run in a VM (QEMU disk, imported config with the network down)                         |
| rbx-b5 4, installed system is a copy of the live root                 | installer run in a VM and a boot of the installed disk                                              |
| rbx-b5 8, installed initramfs is the live medium's                    | LUKS cold boot of an installed VM                                                                   |
| ros-b1 F2, attested switch has no crash-safe order                    | OVMF generation gate with fault injection and a candidate that fails to boot                        |
| ros-b1 F3, rollback keeps a migrated shared `/var`                    | an A/B migration rollback across image builds and VM boots                                          |
| ros-b1 F6, installer wipes a disk by a stale kernel name              | QEMU installer hot-swap and USB live-medium test                                                    |
| ros-b1 F7, no mandatory release qualification target                  | a broken carrier path under `repro test` with image builds and VM boots                             |

## For the guide (Provisional-Issues.md, "Where the failing test lives")

1. **Add: "a marker" means a strict one, and an `xfail` label is not one by default.** Before
   counting a framework's expected-failure option as option 1, check that the run turns red on
   an unexpected pass. reprobuild's fork has an `xfail =` option that only relabels history rows
   and makes a pass an `xpass`. A reader who sees "xfail" in a catalog will take it for option 1.
2. **Option 1 can be a small in-suite marker the repository adds.** Both nim-shm-gset and this
   stage did that, rather than the option-2 branch io-mon used. io-mon's tests sit on branches
   nothing runs, which loses the gate. If the guide keeps option 2, it should say that a branch
   counts only when some CI runs it as a must-fail gate. Otherwise prefer porting the marker,
   which costs one file.
3. **When porting the Nim marker,** check how the target's `test` exposes `testStatusIMPL`. The
   fork passes a pointer, so a verbatim copy does not compile.
4. **Tell the tester to make every fixture step valid under a correct fix, not only under today's
   code.** Both pilots and this stage found a fixture that a correct fix would break: nsg F2
   `== 100`, and here the setup's own `confirm`. The mutation run is what found each one, so the
   guide's "prove it is not vacuous" step belongs at confirmation time as well, not only at fix
   time.
5. **Note that the suite-shape artifacts move.** In reprobuild, adding a test file means
   regenerating four tree-derived artifacts in the same commit, and a source-text case counter
   under-counts template-registered cases.
6. **The reprobuild-pm lifecycle's "cite the issue file in its header comment"** still conflicts
   with the visibility rule (as both pilots said). The test here does not cite it.
