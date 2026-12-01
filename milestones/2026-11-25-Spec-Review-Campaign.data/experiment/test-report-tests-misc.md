<!-- cspell:disable -->

# Stage 3 report: strict expected-failure tests in reproos, agent-harbor, devops-modules and nim-shm-lease (2026-11-29/30)

Session `confirm-tests-misc` on nixos-ci-bare-003 (Linux 6.18.55 x86_64, NixOS), manager `spec-review`.
Clones: `~/spec-review-filing/tests-misc/work/`.

## Pending push to reprobuild agents

None. Nothing in this stage touches the reprobuild repository. The fleet-wide hold (00:11–00:56 m4 time) therefore affected nothing here.

## Visibility, checked myself (unauthenticated `https://github.com/<repo>`)

| Repository                                 | Visibility    | Consequence                                                                                                    |
| ------------------------------------------ | ------------- | -------------------------------------------------------------------------------------------------------------- |
| reproos, nim-shm-lease, devops-modules     | public (200)  | No test, branch name or commit message names a private tracker.                                                |
| reprobuild-pm, metacraft-pm, metacraft-web | private (404) | Not cited from the public repositories.                                                                        |
| agent-harbor                               | private (404) | Its tracker is its own `issues/`, so the tests cite their records, and the attack-shaped F10 test stays there. |

## Summary

| Census row      | Record                                                               | Test (repository: path)                                                                                                                     | Commit                            | Marker                                                             | Landing                                                                                                                                                                                            |
| --------------- | -------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------- | ------------------------------------------------------------------ | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| ros-b1 F1       | reprobuild-pm `2026-11-29-the-incus-image-generation-is-the-hash-…`  | reproos: `tests/test_incus_generation_identity.py` (+ target in `repro/workflows.nim`)                                                      | `0c19cfb`                         | `unittest.expectedFailure`, fixture in `setUpClass`                | ROS_LANDING                                                                                                                                                                                        |
| ah-b4 F03       | agent-harbor `2026-11-08-a-scheduled-run-orphaned-…`                 | agent-harbor: `crates/ah-scheduled-tasks-runtime/tests/orphaned_run_recovery_integration.rs`                                                | `38397a57d` (records `b0f0cbb34`) | `#[should_panic(expected = "DEFECT STILL PRESENT: …")]`            | AH_LANDING                                                                                                                                                                                         |
| ah-b4 F05       | agent-harbor `2026-11-29-concurrency-admission-…` (now `open`)       | agent-harbor: `crates/ah-rest-server/tests/scheduled_task_trigger_admission_race.rs`                                                        | `38397a57d`                       | same                                                               | AH_LANDING                                                                                                                                                                                         |
| ah-b4 F10       | agent-harbor `2026-11-29-admission-checks-the-repository-grant-…`    | agent-harbor: `crates/ah-rest-server/tests/repository_grant_admission.rs`                                                                   | `38397a57d`                       | same                                                               | AH_LANDING                                                                                                                                                                                         |
| nmx-b1 7        | metacraft-pm `2026-11-29-the-gosti-serve-watchdog-…` (now `open`)    | devops-modules: `checks/gosti-serve-busy-not-restarted.nix` (NixOS VM test)                                                                 | `6fc5901`                         | script-level strict form (`check_fixed`, raises `UNEXPECTED PASS`) | `agents` `6f7a654..6fc5901` (direct, ff)                                                                                                                                                           |
| nmx-b1 9        | metacraft-pm `2026-11-29-the-vm-automation-ssh-health-check-…`       | devops-modules: `packages/vm-automation/tests/test_darwin_builder_invocation.py` + check `vm-automation-darwin-builder-invocation`          | `6f7a654`                         | `unittest.expectedFailure`, fixture in `setUpClass`                | `agents` `bfcf6b9..6f7a654` (direct, ff)                                                                                                                                                           |
| nsg-b1 F4       | reprobuild-pm `2026-11-29-a-registrar-suspended-…` (now `confirmed`) | nim-shm-lease: `tests/test_shm_lease_registration_suspend.nim` (+ marker `tests/expected_failure.nim`, seam in `src/shm_lease/arbiter.nim`) | `61c1b3b`                         | the 80-line Nim marker ported from io-mon                          | `agents` `c0ba8f7..61c1b3b` (direct, ff)                                                                                                                                                           |
| nsg-b1 F5       | reprobuild-pm `2026-11-29-the-shared-memory-reaper-frees-a-grant-…`  | —                                                                                                                                           | —                                 | —                                                                  | `no test: the passing behaviour needs an interface the fix must add (where a started grant records its child); without it no fix can satisfy both the child-alive case and the child-dead control` |
| (metacraft-web) | —                                                                    | —                                                                                                                                           | —                                 | —                                                                  | No census row names metacraft-web. Both "metacraft-pm and metacraft-web" TESTABLE rows are metacraft-pm records (nmx-b1 7, 9), and both are owned by devops-modules, so their tests went there.    |

Every test was proven strict in both directions on this host:

- green while its defect stands;
- red once a disposable source mutation removes the defect (patches in the scratchpad, `/tmp/claude-1013/-home-zahary-spec-review-filing-tests-misc/2ec54072-a611-4ac0-9517-ede9e237032e/scratchpad/mut*.patch`);
- each has a control that passes today and must still pass after the fix.

Record updates:

- reprobuild-pm `latest` `57332e77..fe9a1e70` (ff): `af836305` (F4, F5) and `fe9a1e70` (F1).
- metacraft-pm `latest` `c18f1e9..5caf62c` (ff).
- agent-harbor: `b0f0cbb34` on the same branch as the tests.

Records were linted with markdownlint-cli2 and typos (the pm repositories), and with agent-harbor's own pre-commit hooks.

## Marker forms

- **Python** (reproos, devops-modules): `unittest.expectedFailure`, which reports an unexpected success as a failure. It does not tell one failure from another, so every fixture assertion is in `setUpClass`, where a failure is an error and not an expected failure. In the reproos test that includes the rebuild being refused for exactly `immutable generation conflict`. The marked method holds only the fixed behaviour.
- **Rust** (agent-harbor): `#[should_panic(expected = "DEFECT STILL PRESENT: <property>")]`, with that string carried only by the assertion of the fixed behaviour. That pins the failure reason, which a bare `should_panic` does not:
  - a fixture `assert!`, a timeout or a setup error panics with another message, so libtest reports "panic did not contain expected string" (seen once, on a fixture of mine, below);
  - a fix makes nothing panic: "note: test did not panic as expected". Shown by mutation for all three.
- **Nim** (nim-shm-lease): the 80-line marker from io-mon (`expectedFailure`, `checkFixed`, `reportExpectedFailures`), copied as `tests/expected_failure.nim` unchanged but for its provenance note. Stock Nim 2.2.4, so the stock `testStatusIMPL` form applies.
- **NixOS VM test** (devops-modules nmx-b1 7): the test driver has no marker. The script records each unmet property with `check_fixed`, and its subtest raises `UNEXPECTED PASS` when none is unmet. Plain asserts are the fixture.

## Per record

### ros-b1 F1: the Incus generation is the configuration hash alone (reproos)

- **Not flipped, by judgement.** The brief said to flip `tests/test_incus_publication.py`. That test asserts that a _different image under an existing generation_ is refused. The refusal is correct, and the record's own proposed fix keeps it ("Immutability and the conflict refusal then apply to image identity, where they are correct"). Inverting it would encode the wrong fix. The defect is where the generation comes from, so the new test pins that.
- **Test:** `tests/test_incus_generation_identity.py`, `RebuildOfOneConfiguration`.
  - The shipped `build-incus-image.sh` builds two images from one configuration (`tests/golden/installer-artifacts`), over two small rootfs fixtures that differ in one package file. That stands in for a `repro.lock` update.
  - The first bundle is published, and then the rebuild to the same destination.
  - Marked case: the rebuild publishes, under a new generation, and becomes current. Control: republishing the first is idempotent.
  - Registered as `repro build test-incus-generation-identity` and added to the `test` collection.
- **Command:** `python3 tests/test_incus_generation_identity.py` (Python 3.13.13). Output at `0c19cfb`:

  ```
  first: generation=fa0088659a87…  sha256=90a68f94…
  rebuilt: generation=fa0088659a87…  sha256=0e7d5426…
  publish rebuilt: exit=1 stderr='reproos-incus-publication: immutable generation conflict: …'
  test_a_rebuild_with_a_changed_rootfs_is_published_as_a_new_current_generation … expected failure
  test_republishing_the_same_image_is_idempotent … ok
  OK (expected failures=1)
  ```

- **Mutation:** the generation hashed with the staged rootfs gives `unexpected success`, `FAILED (unexpected successes=1)`, exit 1.
- **`repro build` of the target does not run here.**
  - With the catalog at the `repro.lock` pin, tool resolution fails on `tar`: `package "tar" … does not declare provisioning`. The existing `test-incus-reproducibility`, which declares the same `tar`/`xz`, fails identically, so this predates the new target.
  - `--tool-provisioning=path` fails on `gostiPcre`. That is also the repository's own pre-commit hook (`repro lint --tool-provisioning=path`), so that hook cannot run on this host at all.
  - `repro lint --tool-provisioning=nix` passes.
- **Landing:** ROS_LANDING_DETAIL
- **Author:** the clone defaulted to the global address, so the local `user.email` was set to the metacraft-labs one before the commit was pushed (the commit was amended, not yet published).

### ah-b4 F03: an orphaned `Running` run blocks `Forbid` for ever (agent-harbor)

- **Test:** `orphaned_run_recovery_integration.rs`, `after_a_restart_a_run_orphaned_after_its_claim_does_not_block_forbid`. Control: `…_follows_a_recorded_run_that_ended`.
  - The orphan is written by the store's own `create_run` + `claim_pending_run`, then a new Runner starts on the `StubClock`.
  - The dispatcher ends every task `Succeeded`, so either fix direction passes.
  - The claim was never reproduced before; the record said "Inferred from source, not reproduced".
- **Command:** `just test-rust-package-focused ah-scheduled-tasks-runtime after_a_restart` (in `nix develop`; cargo 1.94.1, nextest 0.9.143). Output:

  ```
  earlier run before the fire: state=Running target_task_id=None; next fire: state=Skipped skipped_reason=Some("ConcurrencyForbid") target_task_id=None; launches=0
  DEFECT STILL PRESENT: a run orphaned between its claim and its dispatch record blocks the next Forbid fire: …
  test after_a_restart_a_run_orphaned_after_its_claim_does_not_block_forbid - should panic ... ok
  ```

- **Mutation:** `has_in_flight_run` stops counting a `Running` run with no task. Result: "test did not panic as expected".
- **A fixture caught by its own subject:** the control's first version saw the next fire `Running` with no task yet. That is the same claim-to-record window as the defect, so the wait now requires "skipped, dispatched with its task, or ended".
- **Skipped, as the brief allows:** a second host and Postgres.

### ah-b4 F05: `Forbid` admission is check-then-insert (agent-harbor)

- **Test:** `scheduled_task_trigger_admission_race.rs`, `forbid_admits_one_of_racing_triggers`. Control: `…_sequential_triggers` (`200, 409, 409`).
  - The test holds the SQLite write lock (`BEGIN IMMEDIATE` on its own connection) while it sends six triggers. WAL reads pass, so every handler checks and then waits on its insert.
  - Fixture: no trigger has answered after 2 s with the lock held.
  - The lock does not choose a fix: a serializing transaction waits before its check, and a DB reservation refuses the second insert.
- **Output:**

  ```
  racing triggers: statuses=[200, 200, 200, 200, 200, 200] admitted=6 in_flight=6
  DEFECT STILL PRESENT: racing triggers each pass the Forbid check before any inserts (6 of 6 admitted: …)
  ```

- **Mutation:** a process-wide mutex across the handler's check and insert gives `[200, 409, 409, 409, 409, 409]`, and the case fails with "did not panic as expected".
- **Fixture faults found on the way:**
  - The first target payload was not a valid launch. The server's Runner dispatched the run, which ended `Failed`, so the sequential control was admitted twice.
  - `Server::`/`BoundServer::shutdown_scheduled_tasks_runner` did not stop that Runner in time.
  - The final harness is a read-only server with a valid launch payload: a dispatched run stays `Running` behind a queued task.
- **Record status:** `provisional` → `open` (demonstrated).
- **Skipped:** a Runner fire racing a trigger and two Runners on two hosts (second host); Postgres; the `Replace` half, whose passing rule waits on the owner.

### ah-b4 F10: the repository grant is not applied to an inline repository source (agent-harbor)

- **Test:** `repository_grant_admission.rs`. A launch with no projects and an inline `repo` of mode `git` (a local repository named `backend`) is tried under two grants:
  - `[]` (`an_empty_grant_…`);
  - `["frontend"]` (`a_grant_of_another_repository_…`).
  - Control: no repository under `[]` is admitted. The assertion is a `422` refusal only, so it does not choose how a fix names the inline repository's ID.
- **Output:** both cases answer `launch: 201 Created grant=Some([])` (and `Some(["frontend"])`), then `DEFECT STILL PRESENT: an inline repository source is admitted outside the repository grant … left: 201 right: 422`.
- **Mutation:** `admit_task_request` refuses a non-`none` repo under any grant. Both cases answer `422 closure-outside-grant` and fail "did not panic as expected"; the control stays `ok`.
- **Not covered:** case 2 (`fromSnapshot`, needs a recorded starting point) and the project-closure control (needs an enrolled workspace).

### nmx-b1 9: the darwin builder's runner call fails silently (devops-modules)

- **Test:** `packages/vm-automation/tests/test_darwin_builder_invocation.py`, run by check `vm-automation-darwin-builder-invocation`. It reads the runner call out of `vm-images/darwin/default.nix` and runs it through `automation_engine.py`'s real command line. Two expected failures:
  - the call parses (not exit 2);
  - no `||` fallback swallows the runner's status.
  - Control: the documented `--vnc-host`/`--vnc-port` flags parse.
- **Command:** `nix build .#checks.x86_64-linux.vm-automation-darwin-builder-invocation -L`. Output: `exit=2 … error: ambiguous option: --vnc could match --vnc-host, --vnc-port`, then `OK (expected failures=2)`.
- **Mutation:** the fixed builder call gives `FAILED (unexpected successes=2)`.
- **No test for claims 1 and 2:** needs a macOS VM. Which port and credentials the check should use is the builder's to pass.

### nmx-b1 7: the gosti-serve watchdog restarts a busy daemon (devops-modules)

- **Precondition first.** The gosti source (`vm-harness` sibling `b411757`, `acceptorLoop`) answers 503 to every connection while no worker is idle, the `/v1/info` probe included. That settles the record's open question: healthy saturation does reach the 503 branch.
- **Test:** NixOS VM check `t_gosti_serve_busy_daemon_is_not_restarted`.
  - It runs the real module, gosti, incus and systemd with `serveThreads = 1` and a 5 s watchdog (threshold 3).
  - One legitimate long request, `run --ephemeral --backend incus … -- sleep 75`, fills the pool.
  - The control: a `SIGSTOP`ped daemon is restarted once.
- **Output:**

  ```
  listener answered 503 … consecutive failures = 1/3 … 3/3
  watchdog restarts during the job: 1; MainPID 874 -> 1697; busy-run: '1 exit-code'
  [DEFECT STILL PRESENT] ×3, [OK] EXPECTED FAILURE
  ```

  The job in flight was killed by the restart.

- **Mutation:** the watchdog treats 503 as healthy. Result: `restarts 0 … '0 success'` and `UNEXPECTED PASS`, check red. A first mutation attempt was refused by the module's own shellcheck (an unreachable `503)` arm) and was redone.
- **This host is not short of infrastructure for it:** KVM is present.
- **Record status:** `provisional` → `open`.

### nsg-b1 F4: a registrant stopped after its slot claim loses its slot (nim-shm-lease)

- **The census line "macOS arm64 only" did not hold here.** `arbiterSupported = defined(linux) or defined(macosx)`, and the existing reclaim suite passes on this host, so the test was written.
- **Seam:** `setSlotClaimHook`, in `src/`, compiled only with `-d:shmLeaseScheduleHooks`. It runs right after `registerSlot`'s claim CAS.
  - It is deliberately not a `SchedulePoint`: the kill-injection gate loops over that enumeration with an already-registered victim, so a new point there would turn the gate red.
  - The gate still kills at 31 of 31 points.
  - Rewinding the anchor with `writeSlotAnchor` (as the grace suite does) was rejected. It builds a state an atomic-claim fix could rightly reclaim, so the test would stay red after a correct fix.
- **Test:** a real forked registrant `SIGSTOP`s itself at the seam. The shipping reclaimer then runs for over three graces, a second client registers, and the first resumes.
  - Property: at most one live client holds the slot, and the anchor names it.
  - Control: the same registrant `SIGKILL`ed is reclaimed and its slot handed on.
- **Command:** `just test-registration-suspend` (in `just test`). Output:

  ```
  signal=19 … reclaimed=1 secondGot=true firstFinished=true owner=<first> second=<second>
  [DEFECT STILL PRESENT] …(131): owners <= 1
  [DEFECT STILL PRESENT] …(132): …ownerPid…
  [OK] EXPECTED FAILURE: …
  ```

- **Mutation:** the owner stores moved before the CAS gives `UNEXPECTED PASS`; the control stays `[OK]`.
- **Full suite:** all recipes pass except two load-sensitive measurements (`test-wait-integration` B, `test-obs-integration` B) at load average ~107. They are untouched by the change, and SM-1 passed in an earlier run.
  - `test-fence-shape` needs `objdump` and refuses without it, so it was run under `nix shell nixpkgs#binutils`.

### nsg-b1 F5: the reaper frees a grant whose child still runs

`no test`: the passing behaviour needs an interface the fix must add (where a started grant records its child's pid and start stamp). Today the requester records nothing about the child, so the defect case (child alive, hold) and the control (child dead, release) differ only in what no recorded field can show. No fix could satisfy both. The record says so and stays `provisional`. The platform is not the obstacle.

## Landing, and where I departed from the brief

- **No landing queue for reproos, devops-modules or nim-shm-lease.** The queue serves only agent-harbor (`agents-landing-queue.md` §8: "Until a pilot switches a repository to `landing.mode = queue` … agents push to `agents` themselves"). So:
  - devops-modules and nim-shm-lease were fast-forwarded on `agents` directly;
  - reproos is pushed the same way (see ROS_LANDING).
  - reproos's AGENTS.md says "Changes land on `dev`", but its profile is `product`, whose agent mainline is `agents`.
- **agent-harbor through the queue, registered without `--manager`:** `land_queue.py register --branch test/scheduled-admission-expected-failures --session nixos-ci-bare-003:confirm-tests-misc@spec-review --hub macbook-2012`.
  - The hub knows no session by that name; the queue says notices reach a tmux window here only through `--remote-notify`. The session id `72ed1348…` is also unknown to the hub.
  - The record store `agent-harbor-manifests` was cloned to `work/.repro/records`. A first clone of `repro-workspace-records` was the wrong repository and was removed.
  - AH_LANDING_DETAIL
- **Pre-push hooks:**
  - nim-shm-lease: the fresh clone had **no managed pre-push hook**, so its push ran no `repro check`. Afterwards I installed the hooks (`repro hooks ensure`) and ran `repro check --mode=pre-push`. Lock coherence had nothing needing attention, but the check calls the tree dirty, because `just test` leaves `tests/test_shm_lease_anchor` (not in `.gitignore`, a pre-existing gap). With the hook installed, the next push from a tree that ran `just test` will be refused until that ignore entry exists.
  - devops-modules: no managed hook in the clone either. Its prek hooks ran explicitly before each commit.
  - reproos: installed with `repro hooks ensure` before its push. It needed the `vm-harness` (gosti) and `reprobuild-packages` siblings at the `repro.lock` pins.
- **Commit hooks:**
  - agent-harbor ran its pre-commit hooks on every commit. They caught `eprintln!` (a disallowed method) in the new tests; each printing function now carries a scoped `#[allow(clippy::disallowed_methods)]`, not a file-wide one.
  - nim-shm-lease's `prek` cannot install `uv` on NixOS, so its hooks ran with nixpkgs `pre-commit` instead.
- **`--no-verify`:** not used anywhere. No spec edited, no online review, no attribution trailers, no stash/clean/`reset --hard`. Path-limited commits.
- **Processes killed:** none. My own `timeout 1500` ended the first reproos push hook (its provider compile ran past 25 minutes); the push was re-run without a timeout.
- **Worktrees:** `work/reprobuild-packages`, `work/reprobuild-llm-agent-packages` and `work/agent-harbor` each have a worktree under `work-ah/`. I made them to give agent-harbor's push its own sibling layout. It did not help: `repro check` resolves siblings beside the main checkout, so `work-ah/` can be deleted.

## For the guide (`Provisional-Issues.md`, "Where the failing test lives")

1. **"Flip the existing test" can be the wrong instruction.** When an existing test asserts a refusal the fix keeps, inverting it encodes the wrong fix (ros-b1 F1). The guide could say: find the statement the defect breaks, and pin that; do not invert a neighbour's assertion.
2. **Python's `expectedFailure` is strict about passing but not about the reason.** Put every fixture assertion, including "it failed for exactly this reason", in `setUpClass`/`setUp`, where a failure is an error.
3. **Rust's strict form is `should_panic(expected = …)` with a marker string only the defect assertion carries.** Then a fixture failure reports "panic did not contain expected string". That happened here, and it is how the F05 harness fault was caught rather than miscounted.
4. **A test server's background workers can retire the state a race needs.** In agent-harbor the scheduled-tasks Runner kept dispatching after `shutdown_scheduled_tasks_runner`. Make the state durable through the product's own path (here, a valid launch on a read-only server) rather than by stopping the worker.
5. **A census line about a platform needs checking against the code.** "macOS arm64 only" for nim-shm-lease came from a document, and the arbiter builds and passes on Linux.
6. **Add a seam outside any enumeration a gate loops over,** or the gate goes red for a point its victim cannot reach (nim-shm-lease's kill-injection gate).
7. **`repro check`'s sibling coherence uses the siblings beside the main checkout.** Sessions that serve several repositories from one work directory must give each pin its own layout, or push one repository at a time.
