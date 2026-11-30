<!-- cspell:disable -->

# Report: io-mon gap records as strict expected failures in the suite (2026-11-29)

Session on nixos-ci-bare-001, manager `spec-review`, second stage after
`pilot-io.md` and `pilot-nsg.md`. Repository: io-mon (public; checked myself:
`https://github.com/metacraft-labs/io-mon` returns 200, reprobuild-pm 404).

## Result

| Census row | Record (reprobuild-pm `issues/`)                                               | Test (io-mon)                                                             | Commit on `agents` | Marker form                        | Old branch (deleted)                                              |
| ---------- | ------------------------------------------------------------------------------ | ------------------------------------------------------------------------- | ------------------ | ---------------------------------- | ----------------------------------------------------------------- |
| io-b1 F1   | `2026-11-29-io-mon-says-no-interest-set-can-move-the-grade-…`                  | `tests/posix/test_io_mon_grade_is_invariant_under_interest.nim`           | `d163ea3`          | `expectedFailure` + 1 `checkFixed` | `provisional/grade-is-invariant-under-interest` `447df13`         |
| io-b1 F2   | `2026-11-29-io-mon-windows-records-nothing-a-static-imports-dll-initialiser-…` | `tests/windows/test_io_mon_windows_dll_initialiser_reads_are_covered.nim` | `46b551d`          | `expectedFailure` + 1 `checkFixed` | `provisional/windows-dll-initialiser-reads-are-covered` `d8e62ee` |
| io-b1 F3   | `2026-11-29-io-mon-linux-grades-a-killed-process-complete-…`                   | `tests/linux/test_io_mon_library_load_account_survives_a_kill.nim`        | `8d024f8`          | 2 × `expectedFailure` (kill, exec) | `provisional/library-load-account-survives-a-kill` `ce1b680`      |
| io-b1 F8   | `2026-11-12-lf-7-a-torn-insert-is-not-a-loss-…`                                | `tests/linux/test_io_mon_kill_after_mutation_before_publish.nim`          | `e727c97`          | `expectedFailure` + 1 `checkFixed` | `provisional/kill-after-mutation-before-publish` `956b98a`        |

- The marker is `tests/helpers/expected_failure.nim`, commit `73aa6e8`, with
  its self-test `tests/portable/test_expected_failure_marker.nim` (fixture
  `tests/fixtures/expected_failure_marker/marker_fixture.nim`) and a section in
  `tests/README.md`. `c45ef3d` fixes the self-test on Windows (below).
- Landed: io-mon `agents` `46b6db2..c45ef3d`, a fast-forward. The branch
  `campaign/spec-review-expected-failures` (same tip) is left on origin.
- The four `provisional/<property>` branches are deleted on origin, each with a
  lease on its recorded SHA. `provisional/io-uring-file-io-observation` is not
  mine and was left alone.
- Records: reprobuild-pm `5cf78faa` on `latest`, a fast-forward from
  `7eec32ce`. Each record's Status cell and `Where it lives` bullet name the
  new commit and the marker, and a new dated bullet gives the re-run and the
  mutation. Status values are unchanged (`confirmed`).
- F4, F9, F10 had no test in the pilot (`no test: …` reasons in `pilot-io.md`)
  and still have none. Nothing about this stage changes those reasons.

## The marker

Ported from nim-shm-gset `tests/expected_failure.nim` with the same API and
semantics; 80 lines, depends only on `std/unittest`.

- `expectedFailure "<name>": body` registers `test "EXPECTED FAILURE: <name>"`.
  `checkFixed cond` is the un-inverted assertion the fix must satisfy.
  Ordinary `check`/`require` in the body are the fixture.
- Green (`[OK] EXPECTED FAILURE: …`) only when every fixture check holds and at
  least one `checkFixed` fails (printed as `[DEFECT STILL PRESENT] file(line): cond`).
- Red with `UNEXPECTED PASS` when every `checkFixed` holds. Red as usual when a
  fixture check fails, so a broken setup is never counted as the defect.
- `reportExpectedFailures()` at the end of each file prints the roll-up.
- It lives in `tests/helpers/`, which every runner already puts on the path
  (`scripts/test_catalog.nims`, the Windows CI loop, `repro.nim`, the
  sanitizer script), so no runner or catalog changed. Coverage by the runner
  is the self-test in `tests/portable/`, which every runner discovers: it
  compiles the fixture and checks all three outcomes from exit status and
  output. That also guards the marker's one fragile point, reading
  `std/unittest`'s internal `testStatusIMPL`.
- The self-test is not vacuous: with the marker's `fail()` replaced by
  `discard`, the "fixed" case of the self-test went red.

Self-test output (Linux, and the same on Windows after `c45ef3d`):

```
  [defect-present] exit 0
    |     [DEFECT STILL PRESENT] marker_fixture.nim(22): mode == "fixed"
    |   [OK] EXPECTED FAILURE: the fixed behaviour holds
  [OK] while the defect is present the case is green and says so
  [fixed] exit 1
    |     UNEXPECTED PASS: every checkFixed assertion holds, ...
    |   [FAILED] EXPECTED FAILURE: the fixed behaviour holds
  [OK] once the defect is fixed the case is red with UNEXPECTED PASS
  [fixture-broken] exit 1
    |     .../marker_fixture.nim(21, 15): Check failed: mode != "fixture-broken"
    |   [FAILED] EXPECTED FAILURE: the fixed behaviour holds
  [OK] a broken fixture is red and is not taken for the defect
```

The conversion of each test changed only: the header's status paragraph, one
`import expected_failure`, `test` → `expectedFailure` on the defect case(s),
`check` → `checkFixed` on the property assertion, and `reportExpectedFailures()`
at the end. Every anti-vacuity check and every control is unchanged.

## Per record: failing output at `c45ef3d` and the mutation check

The mutations were disposable: Linux ones in a temporary `git worktree`
(removed; patch kept at
`/tmp/claude-1004/-home-zahary-spec-review-filing-tests-io/6c27d4b5-64f8-4989-8666-8fdaa53e6e40/scratchpad/mutations-linux.patch`),
the Windows one in my own copy `C:\Users\zahary\tio\io-mon`, restored with
`git checkout -- <file>`.

### F1 (Linux; macOS see below)

```
  full: completeness=mcComplete records=15
  file-reads-proc: completeness=mcComplete records=12
  [OK] control: a narrowing that keeps proc grades as the full capture does
  file-reads: completeness=mcIncomplete records=11
    loss: unmonitored subtree/peer (...): spawn child missing process-start parent=0 ...
    [DEFECT STILL PRESENT] test_io_mon_grade_is_invariant_under_interest.nim(135): narrow.completeness == full.completeness
  [OK] EXPECTED FAILURE: a narrowing without proc grades as the full capture does
```

Mutation: the Linux shim's interest gate (`linux_preload.nim`, `emitRecord`)
always wants `mrProcessStart`/`mrProcessExec`/`mrProcessSpawn`. Result:
`file-reads: completeness=mcComplete`, `UNEXPECTED PASS`, `[FAILED] EXPECTED
FAILURE: …`, control `[OK]`, program exit 1. (Mutating `categoryOf` or
`recordWanted` in `types.nim` instead trips io-mon's compile-time table checks.)

### F2 (Windows x64, win-ci-bare-001, Nim 2.2.8, WinLibs gcc 16.1.0)

```
  main-read: dllmain=-1 main=77 completeness=mcComplete marker-recorded=true input-gap=false
  [OK] control: the marker read from main is recorded
  dllmain-read: dllmain=77 main=-1 completeness=mcComplete marker-recorded=false input-gap=false
    [DEFECT STILL PRESENT] ...reads_are_covered.nim(166): namesMarker(dep.records) or dep.completeness == mcIncomplete or hasInputGap(dep.records)
  [OK] EXPECTED FAILURE: the marker read by DllMain is recorded, or the capture says it is not covered
exit=0
```

Mutation (blunt, shows the gate only): `runMonitored` grades every capture
`mcIncomplete`. Result: `UNEXPECTED PASS`, `[FAILED] EXPECTED FAILURE: …`,
control `[OK]`, `exit=1`. Run with the `ci.yml` Windows recipe
(`scripts/build_shim.sh`, then `nim c -r --cc:gcc --path:tests/helpers`).

### F3 (Linux)

```
  exit: ... completeness=mcIncomplete module-recorded=false
  [OK] control: a child that exits normally after an internal load downgrades
  kill: child status=9 signaled=9 completeness=mcComplete module-recorded=false
    [DEFECT STILL PRESENT] test_io_mon_library_load_account_survives_a_kill.nim(192): observedOrDowngraded(dep)
  [OK] EXPECTED FAILURE: a child killed after an internal load is observed or downgrades
  exec: child status=0 signaled=0 completeness=mcComplete module-recorded=false
    [DEFECT STILL PRESENT] test_io_mon_library_load_account_survives_a_kill.nim(196): observedOrDowngraded(dep)
  [OK] EXPECTED FAILURE: a child that execs after an internal load is observed or downgrades
```

Mutation: `scanLoadedLibraries("exec")` at the top of `repro_hook_execve`.
Result: the exec case logs a `library-load coverage gap … (exec)` loss, grades
`mcIncomplete` and fails with `UNEXPECTED PASS`; the kill case stays
`[OK] EXPECTED FAILURE` and the control stays green. **Not exercised:** the kill
case's own unexpected-pass path. No cheap source change fixes a SIGKILL before
the closing scan, so I did not fake one. It uses the same marker as the exec
case in the same file.

### F8 (Linux)

```
  resume: killed-after-unlink=0 exited=1 status=0 completeness=mcComplete mutation-recorded=true
  [OK] control: a traced child resumed after the unlink is recorded and complete
  kill: killed-after-unlink=1 exited=0 status=9 completeness=mcComplete mutation-recorded=false
    [DEFECT STILL PRESENT] test_io_mon_kill_after_mutation_before_publish.nim(182): dep.records.anyIt(...) or dep.completeness == mcIncomplete
  [OK] EXPECTED FAILURE: a child killed after the unlink and before its publish is recorded or downgrades
```

Mutation: the `unlink` interposition (`hooks/linux_preload_runtime.nim`)
reports to the mutation observer before the real call. Result:
`mutation-recorded=true`, `UNEXPECTED PASS`, control `[OK]`.

Linux commands: from the io-mon root, siblings beside it at the `flake.nix`
pins (`nim-stackable-hooks` `ec6b02d`, `nim-shm-queue` `0d60499`,
`nim-shm-gset` `803a4fa`, `nim-cli-spec` `6e0b4e7`), Linux 6.18.55 x86_64,
NixOS, Nim 2.2.4:
`nix develop . -c nim c -r --hints:off --warnings:off --path:tests/helpers <test>`.

## Does the gate run them, and does it go red on an unexpected pass?

- **No CI runs on `agents`**, by policy (`branching-policy.md`, "`agents` Has
  No CI: Local Gates Only", operator decision 2026-09-29). `ci.yml`,
  `ci-reprobuild.yml` and `sanitizers.yml` trigger on `main`/`dev`/`stable`
  (+ `io-mon-fixes`) pushes, pull requests into those, and merge groups.
- **The gate for `agents` is local:** `just test` before a push, plus the
  pre-commit hooks and the managed pre-push `repro check`. The pre-push check
  is lock coherence and lint, not tests; I did not make it run the live suite
  (that would be a product decision, and the suite takes well over an hour on
  this host).
- **`just test` runs them with no change:** `scripts/test_catalog.nims`
  discovers every `test_*.nim` by directory, runs all programs, collects the
  failing ones and raises at the end, so one `UNEXPECTED PASS` makes
  `just test` exit non-zero. Shown above per test (`exit=1` under mutation).
- **CI runs them at promotion:** the `agents-to-dev-<date>` pull request into
  `dev`, and pushes to `dev`, run `ci.yml`: Linux and macOS `just test`, the
  reprobuild arm `repro test` (`repro.nim` discovers the same directories),
  and the Windows loop over `tests/portable` + `tests/windows`, each of which
  fails on a non-zero program exit. So an unexpected pass that reaches `dev`
  turns CI red. I read the workflow; I did not trigger a CI run.
- `repro test` caches execute edges on the test binary and the shim; the marker
  fixture under `tests/fixtures/` is not a declared input. That is the same as
  every existing test that reads a fixture at run time (F1 reads
  `tests/fixtures/fs_snoop_tool/*.c`), and a source fix changes the binary, so
  a fix always re-runs the case.

## The full suite on this branch (Linux)

`just test` at `c45ef3d` covered 111 programs before it was ended by SIGTERM
inside `test_io_mon_shim_fd_path_concurrency` (it hung); I ran the other 26
Linux files one by one: 26/26 pass. Of the 138 programs, everything passed
except two that are **pre-existing on `agents` `46b6db2` and untouched by me**:

1. `tests/portable/test_live_tests_isolate_foreign_preloads.nim` fails
   `t_every_linux_run_test_imports_the_guard_first`:
   `tests/linux/test_io_mon_userns_requirement.nim` (from `65e7d5d`) does not
   start with `import foreign_preload_isolation`. A one-line fix for the
   io-mon owner; outside this task, so not made.
2. `tests/linux/test_io_mon_shim_fd_path_concurrency.nim` hung twice (300 s
   and 240 s timeouts, load average about 16). It is untouched by these
   commits. Not investigated further.

Before this stage the four tests were not in the suite at all; now each is
green while its defect is present.

## macOS

MACOS_PLACEHOLDER

## Landing, and where I departed from the brief

- **No landing-queue registration.** The queue has no io-mon instance:
  `agents-landing-queue.md` §8.1 lists agent-harbor, codetracer and reprobuild
  only, the records database `metacraft-labs/repro-workspace-records` holds no
  `landing/` tree at all, and until a repository is switched to
  `landing.mode = queue` "agents push to `agents` themselves". io-mon's
  `AGENTS.md` has no landing rules. So I pushed the branch and fast-forwarded
  `agents`, as the nim-shm-gset pilot did. If the campaign wants a record
  anyway it can be added later with `land_queue.py register` (no `--manager`).
- **The pre-push gate needed its own remedy.** In this checkout
  `repro check` refused with `committed_lock_dependency_set_unverified …
could not provision the C compiler that compiles the recipe … Daemon
resolution error: [Errno 2] No such file or directory: '<checkout>'`. Its
  printed remedy, `REPRO_BOOTSTRAP_CC=<a gcc-wrapper store path>`, gave
  `repro check: OK`; I used it for every io-mon push (branch, `agents`, the
  four deletions). No `--no-verify` anywhere.
- reprobuild-pm: one path-limited commit, fast-forward to `latest`.
  markdownlint-cli2 and typos are clean on the four records. No clone-local
  hooks in that clone.
- io-mon commits: pre-commit (prek) ran and passed on each. No spec edited, no
  attribution trailers, no stash/clean/`reset --hard`, no online review. Test
  code, branch names and commit messages do not name reprobuild-pm.
- Processes killed, all by PID and all mine: my own per-file loop (bash
  4110727, nim 56352) when it overlapped the orphaned `just test`, and one
  detached relay command (`ah agent kill cmd-18eca006d3b87a7f-85`).

## What to change in the guide

The pilots and this stage disagree in four places.

1. **"Where the failing test lives", option 1 should not stop at "where the
   framework has a marker".** The io-mon pilot read "no marker" as "go to
   option 2", and the result was four branches nothing ran: the gate the
   operator rule asks for did not exist. A small strict marker can almost
   always be written, and it is cheaper than wiring CI to a branch. Proposed
   text: "Where the framework has no such marker, add one to the test helpers:
   it keeps the assertion, separates fixture assertions from the defect's,
   and fails on an unexpected pass. Give it a self-test that runs its three
   outcomes in the suite. Use a branch (option 2) only when neither is
   possible." For Nim, point at `tests/helpers/expected_failure.nim` in io-mon
   (or nim-shm-gset `tests/expected_failure.nim`).
2. **Option 2 needs its gate named, or it is no gate.** "CI runs it as a gate
   that must fail" was written in every pilot record and enforced nowhere. If
   a branch is still used, the guide should require the record to name the
   job that runs it, or say "nothing runs it" in the record.
3. **Say what "the gate" is where `agents` has no CI.** In this workspace it
   is the local `just test` before a push, and CI at promotion into `dev`.
   An expected failure in the suite is covered by both; a branch by neither.
4. **Prove the red, per test, with a disposable source mutation** — not only
   the marker's self-test. Both stages did this; the guide asks only for the
   failing run. Where no cheap mutation exists (F3 kill), the record should
   say so rather than claim it.

Two smaller points for the scaling notes:

- **Run the marker's self-test on every OS the suite runs on.** On Windows
  (Nim 2.2.8) `startProcess(...).outputStream.readAll()` returned only the
  child's first write; `execCmdEx` returned all of it (`c45ef3d`). Linux was
  green with either.
- **Read sibling pins from the active inputs.** I first took them from
  commented-out URLs in io-mon's `flake.nix` and got a build that did not
  compile. The active `flake.nix` inputs agree with `repro.lock` and with the
  pilot.

## Housekeeping

- Linux clones: `~/spec-review-filing/tests-io/work/{io-mon,nim-*,reprobuild-pm,mdg}`.
  The mutation worktree is removed.
- Windows: `C:\Users\zahary\tio\` (a copy of the pilot's `pio\`, with my four
  files) and helper scripts `C:\Users\zahary\tio-*.ps1`, `dbg.nim`. The
  pilot's `pio\` is unchanged.
- macOS: `~/tio/` on m1.
