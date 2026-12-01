<!-- cspell:disable -->

# Stage 3 report: strict expected-failure tests in the CodeTracer family (2026-11-29)

Session `tests-ct`, manager `spec-review`. Host Linux 6.18.55 x86_64. I checked visibility myself,
unauthenticated:

- Public (HTTP 200): codetracer-trace-format, codetracer-js-recorder, codetracer-shell-recorders,
  codetracer-trace-format-spec, codetracer-wasm-recorder and codetracer-wasm-instrumenter.
- Private (404): codetracer-pm.

No test, commit message or branch name in a public repository cites codetracer-pm. The F1 test
cites its record, which lives in codetracer-trace-format-spec, a public repository.

## Summary

| Census row | Record                                                                                                                  | Test owner                                                 | Outcome                                                                                                                                                                                                     |
| ---------- | ----------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| ct-b2 F1   | trace-format-spec `issues/2026-11-29-a-later-filters-exec-only-rule-drops-an-earlier-filters-redaction-patterns.md`     | codetracer-trace-format (Rust)                             | **landed**, `977a7be` on `agents`                                                                                                                                                                           |
| ct-b2 F4   | pm `issues/2026-11-29-js-recorder-records-two-returns-when-finally-returns-and-none-for-a-frame-an-exception-leaves.md` | codetracer-js-recorder (TS/Vitest)                         | **landed**, `d620320` on `agents` (2 cases)                                                                                                                                                                 |
| ct-b2 F7   | pm `issues/2026-11-29-shell-wire-events-name-no-producer-so-a-background-jobs-events-land-in-anothers-frame.md`         | codetracer-shell-recorders (Rust harness driving bash/zsh) | **landed**, `e9ddc7e` on `agents` (Bash + Zsh)                                                                                                                                                              |
| ct-b2 F8   | pm `issues/2026-11-29-shell-recording-ends-at-descriptor-eof-and-background-jobs-write-after-exit.md`                   | codetracer-shell-recorders                                 | **landed**, same commit `e9ddc7e` (Bash + Zsh)                                                                                                                                                              |
| ct-b2 F9   | pm `issues/2026-11-29-wasm-boundary-recording-captures-no-host-write-to-a-modules-exported-memory.md`                   | wasm-instrumenter + wasm-recorder                          | `no test: the producer has no route by which an exported memory reaches it, so the passing test's shape depends on the fix's interface; the record→replay path also crosses codetracer's record-web daemon` |

Records were updated with the test, the commit, the command, the platform, the failing output,
the mutation check and what is not covered:

- trace-format-spec `9a67220` on `latest`, a fast-forward from `2db4056`.
- codetracer-pm `c2ba0371` on `latest`, a fast-forward from `d7d47bd6`.

Record statuses are unchanged: F1, F4, F7 and F8 are `open`, and F9 stays `provisional` with
the reason.

## Marker forms

- **Rust (F1, F7, F8):** `#[should_panic(expected = "DEFECT STILL PRESENT: <property>")]`. Only
  the property's assertion uses that message, and the fixture assertions use other messages.
  This makes it strict about the reason:
  - fixed: nothing panics, and libtest fails the test ("did not panic as expected");
  - fixture broken: a different panic message, and libtest fails the test.

  Each defect test has a passing control beside it. The repository already used pinned
  `should_panic` (`codetracer_trace_writer_nim/tests/nimcache_path.rs`).

- **TypeScript (F4):** a new helper, `tests/helpers/expected-failure.ts`, with
  `expectedFailure(property, body)`. Its semantics follow the Nim marker:
  - the body's assertion is unchanged;
  - an `AssertionError` prints `[DEFECT STILL PRESENT]` and the test stays green;
  - a holding assertion fails the test with `UNEXPECTED PASS`;
  - any other error fails the test.

  Its self-test, `tests/expected-failure-marker.test.ts`, covers the three outcomes. Vitest's
  `it.fails` was rejected because it turns a broken fixture green.

## Per record

### F1: a later exec-only rule drops an earlier redaction

- Test: `codetracer_trace_filter/src/engine.rs` `mod tests`,
  `expected_failure_a_later_exec_only_rule_keeps_an_earlier_redaction`. Control:
  `control_builtin_redaction_alone_redacts_the_secret`.
- Commit: codetracer-trace-format `977a7be`.
- Property: only the record's `Expected` ("must not stop redacting it"). It holds under every
  candidate composition rule that keeps an un-relaxed redaction.
- Command: `nix develop -c cargo test -p codetracer_trace_filter --lib redaction -- --nocapture`
  (rustc 1.92.0).
- Failing output:

  ```text
  assertion `left == right` failed: DEFECT STILL PRESENT: a later exec-only rule relaxed an earlier filter's redaction
    left: Allow
   right: Redact
  test engine::tests::expected_failure_a_later_exec_only_rule_keeps_an_earlier_redaction - should panic ... ok
  ```

- Mutation check: `classify` keeps earlier patterns when a rule has none. The test went red with
  "did not panic as expected" and the other 17 tests stayed green.
- `cargo fmt --check` and clippy `-D warnings` on the crate are clean.
- **A trap I hit:** I ran the mutation in a worktree with `CARGO_TARGET_DIR` pointing at the
  main clone's `target/`. The next run in the main clone used the mutated, newer artifact and
  reported "did not panic", a false unexpected pass. After a `touch` and rebuild it was correct
  again. The recorded output above is from that rebuild. A mutation build must use its own
  target dir.

### F4: JS recorder, two returns with a returning `finally`, none for an unwound frame

- Tests: in `tests/transform/transform.test.ts`, beside "records the exit of a call that falls
  off its end after an early return" (the control):
  - `EXPECTED FAILURE: a call whose finally returns records one completion, with the finally's value`
  - `EXPECTED FAILURE: a call an exception leaves records its completion before the catching caller's next event`
- Commit: codetracer-js-recorder `d620320`.
- Fix-neutral: the `__ct` logs every runtime call, and any method other than step, enter and
  write counts as a completion.
- Command: `npx vitest run tests/transform/transform.test.ts tests/expected-failure-marker.test.ts`
  in the dev shell, after `npm ci` and building instrumenter-core and instrumenter (Node v22.22.2,
  Vitest 3.2.4).
- Failing output:

  ```text
  [DEFECT STILL PRESENT] f records exactly one completion, the value 2
    expected [ 1, 2 ] to deeply equal [ 2 ]
  [DEFECT STILL PRESENT] g records exactly one completion, before h's next event
    expected [] to deeply equal [ true ]
        Tests  35 passed (35)
  ```

- Mutation check: `visitor.ts` stops rewriting the returns of a `try` whose `finally` cannot
  complete normally. The `finally` case went red with `UNEXPECTED PASS` and the rest stayed
  green.
- The exception case's unexpected-pass path was not driven by a product change. The marker
  self-test drives it.
- Prettier was run on the three files. The pre-commit hooks passed.

### F7: shell background jobs land in each other's frames

- Tests:
  - `bash_recording_test.rs` `test_bash_expected_failure_background_jobs_keep_their_frames`
  - `zsh_recording_test.rs` `test_zsh_expected_failure_background_jobs_keep_their_frames`
  - controls `test_{bash,zsh}_foreground_calls_keep_their_frames_control`
  - checks in `tests/common/mod.rs`, with the new reader helper `steps_with_owner`
- Commit: codetracer-shell-recorders `e9ddc7e`.
- Shape: `f & g & wait` is recorded through the launcher with this build's writer, and the `.ct`
  is read back through the Nim reader. The property: one call each at script depth + 1,
  returning 0, with no step on the other job's line and no step holding the other job's local.
- Command:
  `nix develop -c cargo test --test bash_recording_test --test zsh_recording_test -- frames --nocapture`
  - rustc 1.88.0, bash 5.3.3, zsh 5.9
  - siblings at the flake pins: trace-format `096e3f5`, trace-format-nim `30bf1a1`
- Failing output (Bash):
  - `g: expected one call at depth 2 returning Int 0, got [... depth: 3 ...]`
  - `g owns a step on the other job's line 1`
  - `a step of g holds the other job's local a`
  - `- should panic ... ok`
- Zsh: the same, except the line-1 step.
- Stable over 3 runs. **New fact: Zsh has the defect.**
- Mutation check: none. A producer identity is a wire-format change, so there is no small edit.
  The control is the same check on `f; g`.

### F8: events after `EXIT` from a job that outlives the script

- Tests:
  - `test_bash_expected_failure_exit_is_last_when_a_job_outlives_the_script`
  - `test_zsh_expected_failure_exit_is_last_when_a_job_outlives_the_script`
  - controls `test_{bash,zsh}_exit_is_last_when_the_job_is_waited_for_control`
- Commit: the same, `e9ddc7e`.
- The property is the spec's own "Script Exit" sentence: `EXIT` is the stream's last event. It
  does not pin a writer-side reordering fix, which would contradict that sentence. The
  descriptor-EOF hang is not covered: the shipped launchers stage through a file and cannot hang
  (as the record says), and no drain bound is specified.
- Command: as for F7, filtered to `exit_is_last`.
- Failing output: `EXIT code=0` is followed by `STEP …`, `WRITE content="echo \"$x\" …"` and
  `STEP …`. Under Zsh, `VAR name=x value=late` also follows.
- **New facts:** Zsh has the defect, and its late subshell records its variable after `EXIT`.
- Mutation check: `_ct_emit_exit` waits for jobs before it writes `EXIT`. The Bash test went red
  with "did not panic as expected" and the control stayed green. The file was restored with
  `git checkout -- <file>`.
- Clippy: no new findings in the added lines. The repository has pre-existing clippy warnings
  elsewhere; its `lint-rust` recipe runs clippy without `-D warnings`.
- The full `cargo test` passed (69 Bash and 59 Zsh tests among them).

### F9: no test

The reason is above; the record has the details. Once a producer interface for exported memory
exists, the cheapest strict form is a producer-side expected failure in
`recorder-runtime/browser_session.test.js`: assert that the host's write is recorded or refused.
The plan's replay test would follow in codetracer-wasm-recorder.

## Landing, and where I departed from the brief

- **No landing-queue registration.** The brief said to land through the queue and register the
  branch without `--manager`.
  - None of the three repositories' `AGENTS.md` has landing rules.
  - `agents-landing-queue.md` §8.1 lists agent-harbor as the only queue, and codetracer as
    `direct`. The family's recorder and format repositories are not listed at all.
  - The policy says that until a repository switches to `landing.mode = queue`, "agents push to
    `agents` themselves". No record store exists here.
  - So I pushed each branch, then fast-forwarded `agents`, as stage 2 did:
    - trace-format `47fdf93..977a7be`
    - js-recorder `02d1d70..d620320`
    - shell-recorders `b6d71ca..e9ddc7e`

  The branches are left on origin: `spec-review/trace-filter-redaction-survives-composition`,
  `spec-review/one-completion-per-call` and `spec-review/background-jobs-and-exit`. A queue
  record can still be added later with `land_queue.py register` (no `--manager`).

- Landing a strict expected failure on `agents` keeps the gate green until the defect is fixed;
  then the test turns it red.
- **The pre-push gate (`repro check`) needs the siblings at each repository's own pins, in
  independent clones.** It resolves a `git worktree` to its main clone's HEAD, so worktrees did
  not satisfy it. I used:
  - `work/` for trace-format, with trace-format-nim at `5c4b43e`;
  - `work/jsr/` for js-recorder, with trace-format at `0218896` and trace-format-nim at `945cac0`;
  - `work/shr/` for shell-recorders, with trace-format at `096e3f5` and trace-format-nim at
    `30bf1a1`.

  Each push ended with `repro check: OK`. A fresh clone first needs
  `repro hooks ensure --vcs <clone>`.

- The trace-format commit was made before I installed the hooks, so its pre-commit hook did not
  run. The hooks there are `check-added-large-files` and `ban-added-ct-recordings`, and the commit
  adds only Rust source. The js-recorder and shell-recorders commits ran pre-commit, and it passed.
- Spec and pm records were fast-forwarded to `latest`:
  - For codetracer-pm, I first ran `git merge --ff-only origin/latest`, as its `AGENTS.md`
    requires. The 7 arriving commits did not touch these records.
  - markdownlint flags only the pre-existing line-4 header table (MD060, which a newer linter
    version added), plus pre-existing long lines in the trace-format-spec record. typos is clean.
- No spec edited. No `--no-verify`. No stash, clean or `reset --hard`. No processes killed. No
  online reviews. No attribution trailers. All commits were path-limited.

## Pending push to reprobuild agents

None. This session made no reprobuild commits and pushed nothing to reprobuild during or outside
the fleet hold (00:11 to 00:56 m4 time). Every push went to the repositories listed above.

## Housekeeping

- Clones are under `~/spec-review-filing/tests-ct/work/`. `work/sr/` holds a worktree of
  shell-recorders (the branch), used for the runs, and a detached worktree of trace-format at
  `096e3f5`. Both are left in place. `node_modules`, `target/` and `dist/` were left in the clones.
- Scratch files, including the mutation patches, are in
  `/tmp/claude-1004/-home-zahary-spec-review-filing-tests-ct/fee0016c-b24f-4a3e-8b31-f83abf1e7039/scratchpad/`
  (`mutF1.patch`, `mutF4.patch`, `mutF8.patch`, `shell-xfail.out`).

## For the guide

1. Rust's strict form is `should_panic` pinned to a message that only the property's assertion
   carries. Saying "pin the reason" is not enough: the fixture assertions must carry different
   messages.
2. `it.fails` (Vitest), like pytest's non-strict xfail, is not a strict marker, because it turns
   a broken fixture green. A ten-line helper is.
3. A mutation run must not share a build cache with the real tree, or it can produce a false
   unexpected pass (F1 above).
4. Run a shell-recorder record under every shell the recorder supports. Both shell records here
   had measured Bash only, and Zsh had both defects.
