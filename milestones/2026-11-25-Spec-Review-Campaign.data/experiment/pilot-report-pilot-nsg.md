<!-- cspell:disable -->

# Pilot report: strict expected-failure tests for nsg-b1 F1–F3 (nim-shm-gset), 2026-11-29

## Summary

| Record                                | Test (nim-shm-gset, public)                                                                               | Commit                                   | Result at head              | Record status                      |
| ------------------------------------- | --------------------------------------------------------------------------------------------------------- | ---------------------------------------- | --------------------------- | ---------------------------------- |
| F1 late attach after a recycle        | `tests/test_shm_gset_pool.nim`, suite "a producer that attaches after a reset"                            | `2e6d1a9`                                | fails for the stated reason | `confirmed` (expectation proposed) |
| F2 insert during the final union read | `tests/test_shm_gset_transport.nim`, suite "the final union and a producer that is still attached (LF-1)" | `bbeaad6`                                | fails for the stated reason | `confirmed`                        |
| F3 pid-reuse clear of a live producer | `tests/test_shm_gset_reset.nim`, suite "an attacher's dead-entry scan and pid reuse"                      | `a0af3e0` (adds one test seam to `src/`) | fails for the stated reason | `confirmed` (expectation proposed) |

- All three are on branch `campaign/spec-review-pilot-nsg` and landed on `agents` by fast-forward: `803a4fa..5d6b83a`. `5d6b83a` re-measures the suite count stated in the `Justfile` and `verification/README.md`; it changes comments and docs only.
- Records: reprobuild-pm (private) `issues/`, commit `16bafb6e` on `latest` (fast-forward). Each record has a dated Evidence entry and a filled `## Confirmation`. Status is `confirmed`, which is this tracker's state for a demonstrated defect (`reprobuild-pm/Provisional-Issue-Lifecycle.md`). The guide's `open` is not in its vocabulary.
- Full `just test` at `a0af3e0`: 151 `[OK]`, 0 `[FAILED]`, 0 `[SKIPPED]`, and runner parity OK. Of the 151, three are the expected failures and three are their controls. Before the change it was 145.
- Platform: Linux 6.18.55 x86_64, NixOS 26.05, Nim 2.2.4 (the ambient toolchain). macOS and Windows were not run.
- Pre-commit: nim-shm-gset `nix develop .#pre-commit --command prek run --all-files` passed. reprobuild-pm `markdownlint-cli2` and `typos` (through `tools/run_with_dev_shell_tools.sh`) passed on the three records. No `--no-verify`. No spec was edited. No online review.

## The marker: what the framework allows, and what was used

- **`std/unittest` has no expected-failure marker.** It has `skip()`, which is forbidden, and nothing else. No project convention for one existed in nim-shm-gset. There were two related precedents:
  - `Justfile` `verify-models`: `! genmc … -DRELAXED_SEAL`. This inverts an exit code at the runner, which is the operator's "invert an exit code in the test runner". A pass there is red, but any failure counts as the expected one: a compile error or a crash would also pass the gate.
  - `verification/check-publisher-ownership-mutations.sh` runs one case by name, requires a non-zero exit, and greps `[FAILED] <name>`. This one is strict about which case failed.
- **The test runner's constraint.** `scripts/check-runner-parity.sh` requires every `tests/**/*.nim` file to be built and run (`nim c -r`) identically by the `Justfile` and by `shm_gset.nimble`. A runner-level inversion would therefore have to be added to both runners and to the parity gate. Changing that 829-line gate was out of proportion for this pilot.
- **Used: an in-suite strict marker, the first form the guide prefers.** `tests/expected_failure.nim` is 75 lines and new in `bbeaad6`.
  - `expectedFailure "<name>": body` registers an ordinary `test` named `EXPECTED FAILURE: <name>`.
  - Inside the body, `checkFixed cond` is the assertion the fix must satisfy, written un-inverted. While it is false it prints `[DEFECT STILL PRESENT] file(line): cond`.
  - Ordinary `check`s are the fixture and fail the case as usual. This makes the marker strict about the reason: a broken setup is red, not an "expected failure".
  - The case reports `[OK] EXPECTED FAILURE: …` only when every `check` held and at least one `checkFixed` failed.
  - When every `checkFixed` holds, the case **fails** with `UNEXPECTED PASS`, so `just test` and `nimble test` go red. The message tells the fixer to rename `expectedFailure` to `test` and `checkFixed` to `check`.
  - `reportExpectedFailures()` prints a roll-up at the end of each file.
  - How it works: it reads unittest's injected `testStatusIMPL` after the body. That is internal to `std/unittest` in Nim 2.2.4 and could change with Nim.
  - The parity gate accepted it without changes, because the module is covered by being imported.
- **Self-test** (scratch, not committed): `still broken` → `[OK] EXPECTED FAILURE`; `fixed now` → `[FAILED]` with `UNEXPECTED PASS`; `fixture broken` → `[FAILED]` with `Check failed`.
- **Not vacuous:** for each record a disposable-copy mutation of `src/` that removes the defect made the case fail with `UNEXPECTED PASS`, and its control stayed green. The patches are in the scratchpad: `/tmp/claude-1013/-home-zahary-spec-review-filing-pilot-nsg/d5f4dfea-2085-4a4d-aeab-a334e5ff1dc8/scratchpad/mutF1.patch`, `/tmp/claude-1013/-home-zahary-spec-review-filing-pilot-nsg/d5f4dfea-2085-4a4d-aeab-a334e5ff1dc8/scratchpad/mutF2.patch` and `/tmp/claude-1013/-home-zahary-spec-review-filing-pilot-nsg/d5f4dfea-2085-4a4d-aeab-a334e5ff1dc8/scratchpad/mutF3.patch`. The F2 run caught a fixture of mine that was too strict: `yielded == 100` would have rejected a correct fix. It is now `>= 100`.
- **The `provisional/<property>` branch was not needed**, since the suite could hold all three. **The gate:** nim-shm-gset has no CI workflow, and no CI runs on `agents` by policy. The gate that turns red is `just test` / `nimble test`, run locally before a push and on the promotion branch.

## Per record

### F1: a producer that attaches after a reset is bound to the action the chain now serves

- Test: `EXPECTED FAILURE: a producer of A that attaches after the recycle cannot insert into B`, plus the control `a producer of A that attaches before the recycle leaves nothing in B`. The file is `tests/test_shm_gset_pool.nim` (role `lateAttacher`), commit `2e6d1a9`, with no change to `src/`.
- Shape:
  1. Real child C (`xproc`, which is `fork` on POSIX) holds A's `path0` and waits on a file.
  2. `release` A, then `acquire` B. Fixture checks: same `path0`, `recycledAcquires == 1`, generation advanced.
  3. C is released: it attaches, emits, detaches.
  4. Assertion: `checkFixed("from-a" notin unionOfLease(b))`.
- Command: `nim c -r --hints:off --threads:on --warning:BareExcept:off --path:src --path:tests -d:shmGSetScheduleHooks tests/test_shm_gset_pool.nim`
- Failing output:

  ```
  [late attacher] exit status 10 (2 = attach refused, 10 + ord(EmitStatus) after an attach; emInserted = 10)
  [DEFECT STILL PRESENT] test_shm_gset_pool.nim(1076): "from-a" notin unionOfLease(b)
  [OK] EXPECTED FAILURE: a producer of A that attaches after the recycle cannot insert into B
  ```

### F2: an insert that succeeds while the final union is read can be missing from it

- Test: `EXPECTED FAILURE: an insert that succeeds while the final union is read is in it or marks it incomplete`, plus the control `an element emitted before the final read is in the union`. The file is `tests/test_shm_gset_transport.nim`, commit `bbeaad6` (which also adds the helper), with no change to `src/`.
- Shape:
  1. No new seam was needed: `items` is an iterator, so the consumer's loop body runs inside the walk.
  2. On the 100th yield, an in-process producer emits an element whose home slot is below every occupied slot.
  3. Fixture checks: `emInserted`, and a second walk finds the element.
  4. Assertion: `checkFixed(late in got or host.growthFailures() > 0'u64)`.
- Command: `nim c -r --hints:off --threads:on --warning:BareExcept:off --path:src --path:tests tests/test_shm_gset_transport.nim`
- Failing output:

  ```
  [DEFECT STILL PRESENT] test_shm_gset_transport.nim(376): late in got or host.growthFailures() > 0'u64
  [OK] EXPECTED FAILURE: an insert that succeeds while the final union is read is in it or marks it incomplete
  ```

- Still open, as the record says: whether io-mon's `finishMonitor` waits for every producer before it reads.

### F3: a registry scanner that pauses can clear a live producer whose pid reused a dead one

- Test: `EXPECTED FAILURE: a scanner that pauses on a dead pid cannot clear a live producer that reused it`, plus the control `a scanner that pauses on a dead pid clears it when nothing reused it`. The file is `tests/test_shm_gset_reset.nim`, commit `a0af3e0`.
- **It touches `src/`:** it adds the seam `spBeforeDeadProducerClear`, which the record's plan called for.
  - It is appended to `SchedulePoint`, so every existing ordinal is kept.
  - It is called in `reclaimDeadProducers` between `pidAlive` and the CAS.
  - It is a compile-time no-op without `-d:shmGSetScheduleHooks`.
  - The test is therefore not "only the test" in the strictest sense. The seam was the cheapest way to make the pause deterministic.
- How the pid reuse is made deterministic:
  1. The case re-executes the test binary under `unshare -Ur --pid --fork --mount-proc` (util-linux 2.42.3; needs unprivileged user namespaces).
  2. Inside that namespace, writing `ns_last_pid` gives P the dead pid.
  3. The child prints `KEY=VALUE` lines, and the unittest case asserts on them.
  - It is Linux only. Elsewhere the pair is declared with `notApplicableHere` (the repo's loud not-a-skip form).
- Assertions: `checkFixed` that P is in the registry, that `attachedProducers == 129`, and that `reset` returns `rsBusyProducers`.
- Command: `nim c -r --hints:off --threads:on --warning:BareExcept:off --path:src --path:tests -d:shmGSetScheduleHooks tests/test_shm_gset_reset.nim`
- Failing output:

  ```
  [pid-reuse scenario, reuse] D_EXIT=0  D_PID=2  FULL_BEFORE=true  D_ENTRY_BEFORE=true  S_AVAILABLE=true  HOOK_FIRED=true  FIXTURE_ERR=  P_PID=2  P_REGISTERED=false  D_ENTRY_AFTER=false  ATTACHED=128  RESET=rsReset
  [DEFECT STILL PRESENT] test_shm_gset_reset.nim(1282): o.getOrDefault("P_REGISTERED") == "true"
  [DEFECT STILL PRESENT] test_shm_gset_reset.nim(1283): o.getOrDefault("ATTACHED") == $(MaxRegisteredProducers + 1)
  [DEFECT STILL PRESENT] test_shm_gset_reset.nim(1284): o.getOrDefault("RESET") == $rsBusyProducers
  [OK] EXPECTED FAILURE: a scanner that pauses on a dead pid cannot clear a live producer that reused it
  ```

## Landing: where I departed from the brief

- **No landing-queue registration.** The brief said to register the branch with the landing queue, without `--manager`. I did not.
  - The queue (`agent-harbor/scripts/land_queue.py`, `TARGET = "agents"`, `REPO = "agent-harbor"`) has instances and a registry only for agent-harbor. The record store holds only `landing/agent-harbor/`, and no queue process runs here.
  - `metacraft-dev-guidelines/policies/agents-landing-queue.md` says: "Until a pilot switches a repository to `landing.mode = queue`, … agents push to `agents` themselves." `repro-workspace.toml` sets no landing mode for nim-shm-gset.
  - A registration for nim-shm-gset would be a record that no queue reads. So I pushed the branch and fast-forwarded `agents` to it (`803a4fa..5d6b83a`). `agents` had not moved since the run.
  - If the campaign wants the registration anyway, it can still be added: `land_queue.py register --repo nim-shm-gset --branch campaign/spec-review-pilot-nsg …`.
- **nim-shm-gset has no `AGENTS.md`.** I followed the workspace `branching-policy.md`: product repo, land on `agents`, local gates only.
- **The fresh clones defaulted to the global author address.** I set the local `user.email` to the metacraft-labs address that the repositories' history uses.
- **The test does not cite the issue.** reprobuild-pm's lifecycle says to "cite the issue file in its header comment", but nim-shm-gset is public and reprobuild-pm private (both checked with `gh repo view`), so the operator's rule wins. Some existing nim-shm-gset tests do cite reprobuild-pm issue files, for example the header of the retired-shard suite in `test_shm_gset_hooks.nim`. That is outside this pilot's scope, but the campaign may want to know.
- **The branch `campaign/spec-review-pilot-nsg` is left on origin.**

## For scaling to other repositories

1. **Check the framework first.** pytest has `xfail(strict=True)`. Rust has none: use `#[should_panic]` only where the panic message is matched, since that is an inverting marker otherwise. Nim's `std/unittest` has none, so copy `tests/expected_failure.nim`: it is self-contained and depends only on `std/unittest`.
   - Its idea carries to any framework that exposes a per-test status: keep the assertion, separate fixture assertions from defect assertions, and fail on an unexpected pass.
   - Where the framework hides the status, use the runner form the repo's own mutation script uses: run the case by name, require a non-zero exit **and** the expected `[FAILED] <name>` line, and fail on any other outcome.
2. **Look for gates that pin the suite's shape.** Here that was the runner-parity gate, plus the documented `[OK]` counts in the `Justfile` and `verification/README.md`, which the repo asks to be re-measured. Adding cases to existing, already-registered files avoided touching the runners.
3. **Look for a pause point the API already gives before adding a seam.** F2's iterator body was one. Where a seam is needed (F3), say so in the record, because it changes `src/`.
4. **For pid reuse and similar OS-level races,** a user plus pid namespace re-exec makes them deterministic on Linux without root.
5. **Check how the repository lands.** The landing queue serves agent-harbor only. For every other product repository the policy today is a direct push to `agents`.
