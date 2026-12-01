<!-- cspell:disable -->

# Pilot report: pinning io-mon gap records with failing tests (2026-11-29)

Session on nixos-ci-bare-001. Manager `spec-review`. Repository: io-mon.

Records are in reprobuild-pm `issues/`. They were updated in one commit,
`48b69b44` on `latest`, a fast-forward from `ae17c950`.

## Result in one table

| Census row | Record (reprobuild-pm `issues/`)                                               | Outcome                                                                                                                                                                                                      | Test (io-mon)                                                             | Branch / commit                                                   | Status now                                                                 |
| ---------- | ------------------------------------------------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | ------------------------------------------------------------------------- | ----------------------------------------------------------------- | -------------------------------------------------------------------------- |
| io-b1 F1   | `2026-11-29-io-mon-says-no-interest-set-can-move-the-grade-…`                  | **fails for the stated reason** (Linux)                                                                                                                                                                      | `tests/posix/test_io_mon_grade_is_invariant_under_interest.nim`           | `provisional/grade-is-invariant-under-interest` `447df13`         | confirmed (the behaviour test is no longer owed)                           |
| io-b1 F2   | `2026-11-29-io-mon-windows-records-nothing-a-static-imports-dll-initialiser-…` | **fails for the stated reason** (Windows x64)                                                                                                                                                                | `tests/windows/test_io_mon_windows_dll_initialiser_reads_are_covered.nim` | `provisional/windows-dll-initialiser-reads-are-covered` `d8e62ee` | confirmed (expectation proposed)                                           |
| io-b1 F3   | `2026-11-29-io-mon-linux-grades-a-killed-process-complete-…`                   | **fails for the stated reason** (Linux), for SIGKILL **and** for exec                                                                                                                                        | `tests/linux/test_io_mon_library_load_account_survives_a_kill.nim`        | `provisional/library-load-account-survives-a-kill` `ce1b680`      | confirmed                                                                  |
| io-b1 F4   | `2026-10-20-io-mon-windows-ipc-connect-does-not-record-alpc.md`                | `no test: the passing capture depends on the owner's pending choice among five options`                                                                                                                      | none                                                                      | none                                                              | open (needs owner decision), unchanged; dated note added                   |
| io-b1 F8   | `2026-11-12-lf-7-a-torn-insert-is-not-a-loss-…`                                | **fails for the stated reason** (Linux), mutation half (`unlink`)                                                                                                                                            | `tests/linux/test_io_mon_kill_after_mutation_before_publish.nim`          | `provisional/kill-after-mutation-before-publish` `956b98a`        | confirmed; fix mechanism needs owner decision                              |
| io-b1 F9   | `2026-11-29-io-mon-linux-descendant-guard-finishes-on-its-first-empty-sweep-…` | `no test: needs a deterministic point inside one /proc sweep; io-mon has no seam there`                                                                                                                      | none                                                                      | none                                                              | provisional, with the reason                                               |
| io-b1 F10  | `2026-11-29-an-io-mon-reader-older-than-the-scope-stamps-…`                    | `no test: the stated test cannot fail at head`. Every pre-stamp reader refuses every current (iomon v2) capture. The false accept was **measured** for v1 captures written between 2026-09-10 and 2026-11-08 | none                                                                      | none                                                              | provisional; closure (naming `75a4ccb`) or a rewrite proposed to the owner |

All four test branches are exactly one commit on top of io-mon `agents`
`46b6db2`, and each holds only its test file. They were pushed one at a
time through the reprobuild-managed pre-push hook (`repro check: OK`). Each
test also carries a control that passes today. Each test was run twice with
the same result.

## The marker form, and what io-mon's framework allows

- **No strict expected-failure marker exists.** io-mon uses Nim `std/unittest`,
  which has `skip()` and nothing like xfail. The runner
  (`scripts/run_tests.nims`, `scripts/test_catalog.nims`) compiles and runs
  every `test_*.nim` with `nim c -r` and treats a non-zero exit as failure.
  It has no list of expected failures and no exit-code inversion. CI
  (`ci.yml`) calls the same per-file loop in pwsh on Windows.
- **The one project convention is the kind the rule forbids.**
  `tests/linux/test_io_mon_linux_inline_asm_exit_group.nim` has an
  `IO_MON_M9R63_XFAIL` env var. It swaps the assertions for their inverse
  ("the CURRENT baseline REGRESSES"). That is an assertion-inverting marker,
  so I did not use it.
- **So the form used is guide option 2:** one `provisional/<property>`
  branch per test. io-mon already had one such branch
  (`provisional/io-uring-file-io-observation`), so the name follows a
  precedent.
- **Nothing runs these branches yet.** `ci.yml` triggers on pushes to
  `main`, `dev`, `stable` and `io-mon-fixes` only, and on PRs to the first
  three. "CI should run it as a gate that must fail" is written in every
  record and commit message, but it is not enforced. Making it real needs
  something like a workflow on `provisional/**` that runs the branch's added
  test files and turns red on exit 0, which would mean an unexpected pass.
- **A cheap way to get option 1 in the suite** would be a runner change (I
  did not make it): `run_tests.nims` reads a committed list of
  `{file, expected-failure reason string}`. For a listed file it requires a
  non-zero exit **and** the reason string in the output, and it fails the
  suite on exit 0. Matching the reason string stops a setup or compile
  failure from counting as the expected failure. That is a product change
  for the io-mon owner, so it was out of scope for a test-only commit.
- **Visibility.** I checked it myself, unauthenticated. io-mon and its four
  siblings return 200, and reprobuild-pm returns 404. The tests, commit
  messages and branch names do not name reprobuild-pm.
  reprobuild-pm's own `Provisional-Issue-Lifecycle.md` §2.1 step 5 says
  "cite the issue file in its header comment". That conflicts with the
  operator's visibility rule, and the rule won. The pm lifecycle text should
  probably say so.

## Per record

### F1: the grade under an interest without `proc` (Linux)

- Test: `tests/posix/test_io_mon_grade_is_invariant_under_interest.nim`,
  branch `provisional/grade-is-invariant-under-interest`, commit `447df13`.
- What it does: the real CLI and shim capture the `fs_snoop_tool` fixture
  three times: full interest, `--interest file-reads,proc` (the control) and
  `--interest file-reads`. It asserts each narrowed grade equals the full
  grade.
- Command (io-mon root, siblings beside it at the `flake.nix` pins):
  `nix develop . -c nim c -r --hints:off --warnings:off --path:tests/helpers tests/posix/test_io_mon_grade_is_invariant_under_interest.nim`
- Failing output:

```
  full: completeness=mcComplete records=15
  file-reads-proc: completeness=mcComplete records=12
  [OK] control: a narrowing that keeps proc grades as the full capture does
  file-reads: completeness=mcIncomplete records=11
    loss: unmonitored subtree/peer (...): spawn child missing process-start parent=0 child=3259170 childstart= path=
    ...(132, 30): Check failed: narrow.completeness == full.completeness
  [FAILED] a narrowing without proc grades as the full capture does
```

- Not covered: the macOS exec-count variant (no macOS host was used).

### F2: Windows `DllMain` reads before injection

- Test: `tests/windows/test_io_mon_windows_dll_initialiser_reads_are_covered.nim`,
  branch `provisional/windows-dll-initialiser-reads-are-covered`, commit
  `d8e62ee`.
- Run on win-ci-bare-001 (Windows 10.0.26200 x64, Nim 2.2.8, WinLibs gcc
  16.1.0), in `C:\Users\zahary\pio\` with the siblings at the pins. I left
  that directory in place. The command was the `ci.yml` "Windows complete
  suite (x64)" recipe: `bash scripts/build_shim.sh`, then
  `nim c -r --hints:off --warnings:off --cc:gcc --path:tests/helpers --out:build/test-bin/<stem>.exe <test>`.
- What it does: gcc builds a DLL whose `DllMain` reads a marker file, and an
  importer that imports it statically. The monitored root starts the
  importer, which makes it a grandchild injected through the entry park. The
  test asserts that the marker is recorded, or the capture is `mcIncomplete`,
  or it carries an input-channel capability gap.
- Failing output:

```
  main-read: dllmain=-1 main=77 completeness=mcComplete marker-recorded=true input-gap=false
  [OK] control: the marker read from main is recorded
  dllmain-read: dllmain=77 main=-1 completeness=mcComplete marker-recorded=false input-gap=false
  [FAILED] the marker read by DllMain is recorded, or the capture says it is not covered
```

- Not covered: the TLS-callback variant.

### F3: the library-load account when the closing scan never runs (Linux)

- Test: `tests/linux/test_io_mon_library_load_account_survives_a_kill.nim`,
  branch `provisional/library-load-account-survives-a-kill`, commit `ce1b680`.
- What it does: a forked child makes a load the shim cannot see, then exits
  normally (control), is SIGKILLed, or execs. The load is simulated with
  libc's own `dlopen`/`dlclose`, the method of the existing closure test.
- Failing output: the control downgrades with a `library-load coverage gap`.
  `kill` gives `completeness=mcComplete module-recorded=false` [FAILED], and
  `exec` gives `completeness=mcComplete module-recorded=false` [FAILED].
- New fact: the exec path, which the record had "from reading only, not
  checked", is measured. An internal load followed by exec is unaccounted
  with no kill at all. I left the severity at Medium for the owner.

### F8: LF-7, a kill between a mutation and its publish (Linux)

- Test: `tests/linux/test_io_mon_kill_after_mutation_before_publish.nim`,
  branch `provisional/kill-after-mutation-before-publish`, commit `956b98a`.
- Technique: the monitored root traces its child (`PTRACE_TRACEME`,
  `PTRACE_SYSCALL`, `PTRACE_GET_SYSCALL_INFO`, so no arch registers). At the
  syscall-exit stop of the `unlink` that removed a pre-existing file, it
  sends SIGKILL. That is deterministic: the process dies before it returns
  to user space, where the shim publishes. The assertion (recorded or
  `mcIncomplete`) is neutral between fix options 1, 2 and 3.
- Failing output: `resume` gives `completeness=mcComplete mutation-recorded=true`
  [OK], and `kill` gives `killed-after-unlink=1 ... completeness=mcComplete mutation-recorded=false`
  [FAILED].
- Not covered: the read cases (thread or shared mapping) and
  `sendfile`/`copy_file_range`/`splice`. The same ptrace technique would
  cover `sendfile` into a pipe cheaply. The read cases need an element the
  open has not already recorded.

### F4: ALPC: no test

The record's own text says the test can only be written once the behaviour
is decided. The five options give different passing captures: an
`mrIpcConnect`, a new record kind, or a declared gap with no record. Option
5 also reverses §4.5. Any assertion written now encodes one option. A
Windows host was available (F2 ran there), so the platform was not the
blocker. A dated note in the record gives the test shape to use once an
option is chosen.

### F9: Linux descendant guard: no test

The escape needs three things inside one `/proc` sweep: C created after
the sweep passed C's slot, and P dead before both its slot and the
`liveLedgerEntries` check. The only seam, `linuxTreeGuardRoundHook`, fires
after both, and a test built on it would stay red after a correct
"vanished process" fix. The deterministic version needs a user+pid
namespace that holds the io-mon host too (the guard fails closed on a
foreign pid namespace), `ns_last_pid` writes, and a ptrace driver over P, C
**and the guard itself mid-sweep**. The alternative is a product-side sweep
seam. Estimate: a day of fragile work, so not cheap.

### F10: old reader and scope stamps: no test, measured

- At head (`46b6db2`), the writer emits iomon **v2**. That has been true
  since `75a4ccb`, 2026-11-08. The pre-stamp reader `dd5f511` (the parent of
  `cd41099`) has `IomonVersion = 1` with an exact-match check. It refuses
  the full, `--evidence reads-only` and `--interest file-reads,proc`
  captures alike: `REFUSED: unsupported iomon version`. Every reader that
  accepts v2 knows the stamps. So the record's test would pass today.
- I measured the historic window: the last v1 writer `ac06360`, built with
  its own sibling pins, produced narrowed captures stamped
  `evidence=esReadsOnly` / narrowed interest. Reader `dd5f511` decoded them
  as `mcComplete` (`DECODED completeness=mcComplete records=44`), with no way
  to see the narrowing.
- Left as provisional with a proposal: close it naming `75a4ccb`, or rewrite
  it against the `types.nim` rule that "a new token inside a record's
  `detail` is NOT" a version-bump change. A check on that rule would be a
  lint, not a behaviour test.

## What scaled, and what did not (for other repositories)

- **The cost was the environment, not the test.** io-mon's live tests build
  the real CLI and shim. That needs `nix develop` (plain `nim` failed on a
  missing `readelf`) and the four siblings at the `flake.nix` pins beside the
  checkout. Once that was set up, each Linux test took one write and one run
  (about 30–60 s).
- **Reuse the repository's own simulations.** F3 reused the closure test's
  `dlsym`-libc trick. F2 and F8 reused the fixture patterns of
  `tests/windows` and `tests/posix`. That kept each test about 150–200
  lines, with an explicit control.
- **ptrace syscall-exit stops are a general tool for "killed between X and
  Y" records.** They worked unprivileged with `ptrace_scope=1`, because the
  monitored root traces its own child.
- **Some records stop at re-reading at head.** F10's premise had already
  been removed by an unrelated change (a wire-version bump). Check the
  current head before building old builds.
- **The pre-push gate needs one ref per push, matching HEAD**
  (`outgoing-current requires exactly one pushed ref`). A fresh clone needs
  `repro hooks ensure --vcs <clone>` to get the managed hook at all.
- **The landing queue was not used**, deliberately. It lands registered
  branches on `agents`, and landing a must-fail test there would turn
  `agents` red. The provisional branches are pushed but not registered.
  Nothing was landed on io-mon `agents`.
- reprobuild-pm: one path-limited commit, rebased onto 11 new commits that
  did not touch the same files, then fast-forwarded to `latest`. No push hook
  is installed in that clone. markdownlint (filtered to the seven files) and
  typos are clean.

## Housekeeping

- Clones: `~/spec-review-filing/pilot-io/work/{io-mon,reprobuild-pm,nim-*}`
  are full history (`--filter=blob:none`). Temporary worktrees for the old
  builds have been removed.
- Windows workspace left at `C:\Users\zahary\pio\` on win-ci-bare-001.
- No spec was edited. No stash, clean or `reset --hard`. No `--no-verify`.
  No processes killed. No attribution trailers.
