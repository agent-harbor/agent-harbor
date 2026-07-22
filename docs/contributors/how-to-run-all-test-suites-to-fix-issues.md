# How to Run All Test Suites to Fix Issues

This guide describes how to drive **every** automated test suite in the
Agent Harbor monorepo to a green state, and the standards that fixes must
meet. It is written for a contributor (human or agent) whose job is _not_
"make the command exit 0" but "make the product correct, and prove it with
strong tests".

## The Standard (read this first)

When a suite fails, the goal is a **production-ready** fix. That means:

- **Find the root cause.** A failing assertion is a symptom. Trace it to the
  actual defect — in product code, test harness, fixture, or environment —
  before touching anything. "It passes now" is not evidence of a fix; an
  explanation of _why it failed and why the change addresses that_ is.
- **Do not disable tests.** No new `#[ignore]`, no commenting-out, no
  deleting a failing test, no `.skip`/`it.skip`/`test.skip`, no `xfail`, no
  narrowing a test filter to dodge the failure.
- **Do not weaken assertions.** Don't loosen an exact match to `contains`,
  don't widen a tolerance, don't replace a value check with a
  non-null check, don't lower an expected count. Assertions must stay
  **grounded in the product specs** (`specs/`), not in whatever the code
  currently happens to emit.
- **Do not rely on graceful skips.** The repo has a deliberate skip
  mechanism (`ci-skip-tracker`, see
  [how-to-skip-tests-in-CI.md](./how-to-skip-tests-in-CI.md)) for tests that
  genuinely cannot run in a given environment (no FUSE, no GPU, no root). A
  skip is acceptable **only** when the prerequisite is truly unavailable on
  the current machine and the skip is recorded and surfaced. It is **never**
  an acceptable way to make a real failure disappear. If a test _can_ run
  here, it _must_ run — provision the prerequisite instead of skipping.
- **Strengthen, don't paper over.** If a test was passing for the wrong
  reason (asserting on a stale value, or skipping silently), fixing it to be
  correct is in scope even if it was "green" before.

If a fix would violate any of the above, stop and escalate instead — the
correct outcome may be a product-code change, not a test change.

## Environment Prerequisites

All suites assume the **Nix dev shell** (the repo's `direnv`/`flake.nix`
`default` devshell). Confirm before running anything:

```bash
echo "$IN_NIX_SHELL"      # should be "impure" (or "pure")
just --version            # just is the canonical task runner
cargo-nextest --version   # Rust test runner
yarn --version            # Yarn Berry (PnP) for JS workspaces
node --version
prek --version            # pre-commit-compatible hook runner
```

CI runs **everything through `just` targets** by policy (see the header
comment in `.github/workflows/ci.yml`), so any command below reproduces CI
exactly. If a target works in CI but not locally, the difference is almost
always the environment — fix the environment, not the test.

Key environment flags:

- `AH_DEV_MODE=1` — set by CI for the Rust test job; isolates daemon sockets
  and mount points per checkout so concurrent runs don't cross-fire. Mirror
  it locally when reproducing CI test behavior.
- `CI=1` — activates the `ci-skip-tracker` skip path. Leave it **unset**
  locally so that environment-gated tests actually attempt to run (and you
  discover what's missing) rather than silently recording a skip.

> ⚠️ **Host-side scope warning.** `just test-all` runs the _entire_ workspace
> validation stack. Prefer the per-suite targets below for issue fixing. Start
> Rust triage with `just test-rust`, then use focused `just test-rust-single`
> and `just test-rust-package` commands while iterating.

## The Suites

Run them in roughly this order — cheapest signal first, so you fix lint and
fast unit failures before paying for the heavy compile-and-run suites.

### 0. Lint / format / hygiene — `prek run --all-files`

This is the `lint` CI job. It must be **fully green**.

```bash
yarn                      # CI runs `yarn && prek run --all-files`
prek run --all-files
```

Many hooks auto-fix (rustfmt, shfmt, prettier, taplo). Re-run until clean,
then review and stage the changes. Spell-check (`cspell`) failures are fixed
by correcting the typo, or — only for real domain terms — adding the word via
`just allow-words <word>`. Link-check failures use `just allow-urls <url>`
for URLs that are valid but fail automated probing. See
[how-to-fix-pre-commit-issues.md](./how-to-fix-pre-commit-issues.md).

### 1. Rust workspace tests — `just test-rust`

The largest suite. The target chain is:

```
just test-rust
  └─ clean-ci-skipped-tests      # reset skip tracker
  └─ build-rust-test-binaries    # compile all test binaries (heavy, slow cold)
  └─ build-loop-driver           # tsc-compile the loop driver helper
  └─ cargo nextest run ...       # execute via nextest
```

Useful narrower targets while iterating on one failure:

```bash
just test-rust-package <crate>          # single crate, skips workspace enumeration
just test-rust-package-focused <crate>  # pure crate tests; skips global helper pre-build
just test-rust-rerun-failed             # re-run only what failed last time
just test-rust-single <substring>       # run one test by name substring
just test-rust-verbose                  # full output (this is what CI's `ci-test` mirrors)
just test-rust-shard <n> <total>        # reproduce a specific CI shard
```

Use `just test-rust-package-focused` only when the selected tests do not spawn
Agent Harbor helper binaries from `target/debug`. Use `just test-rust-package`
when in doubt; it performs the global helper-binary pre-build first.

#### The resource guard — why bare `cargo nextest`/`cargo test` is blocked

Every `just test-*` target routes through `scripts/run-test-suite.sh`, and a
nextest setup script (`scripts/check-test-resource-guard.sh`) **hard-fails any
run that did not go through that wrapper**. When you hit it, read the header of
`scripts/run-test-suite.sh` — it explains the rationale in full. In short, the
wrapper:

- Derives a **worktree-specific `TMUX_TEST_SOCKET`** (hashed from the worktree
  root). PTY/TUI tests drive `tmux`; without a per-worktree socket, two
  checkouts running tests at once share one server and **cross-fire** — panes,
  windows, and agent processes from one worktree leak into another's captures.
  This is the single most common source of "flaky" TUI/recorder failures:
  tests that pass alone but fail when another worktree (or a wedged leftover
  one) is active — i.e. fail under load, pass in isolation.
- Caps memory via a cgroup scope on Linux (prevents the suite OOM-killing the
  host), and cleans stale Agent Harbor temp dirs on startup.

So: **always use `just test-*`.** If `just test-rust` is too broad or fills the
disk, narrow with `just test-rust-package` / `just test-rust-single` — do _not_
drop down to bare `cargo nextest`. When the guard fires, the fix is to switch to
a `just` target, not to work around the guard. The guard _can_ be bypassed with
`AH_TEST_RESOURCE_GUARD=1`, but that skips the tmux isolation, cgroup cap, and
xvfb/env setup; it is only safe when no other worktree is running tests and you
are not running PTY/TUI/recorder tests concurrently. Reaching for it to "just
run cargo directly" is how you manufacture cross-worktree flakes and then waste
hours chasing phantom bugs.

CI shards the suite (3 Linux shards, 1 macOS) and gates on a single
`Rust tests` job. To reproduce a CI shard exactly:
`AH_DEV_MODE=1 just test-rust-shard 1 3`.

Some Rust tests are environment-gated through `ci-skip-tracker`
(`skip_in_ci!`/`skip_in_ci_async!`). Locally (with `CI` unset) they attempt
to run. If one needs a daemon, filesystem, or binary, provision it:

```bash
just check-test-environment        # reports which capabilities are present/missing
just create-test-filesystems       # ZFS/Btrfs loopback test filesystems (needs root)
just start-ah-fs-snapshots-daemon  # snapshot daemon for AgentFS sandbox tests
just build-cgroup-tests            # build helper binaries some tests exec
```

Do **not** let a test skip just because a prerequisite is missing — install or
start the prerequisite so the assertion actually executes.

### 2. WebUI — unit, scenario, E2E

Mirrors `.github/workflows/webui-tests.yml`. Unit and scenario are the
**required** gates; E2E/perf are browser-based.

```bash
just webui-test-unit       # ah-webui-ssr-sidecar vitest unit tests (required)
just webui-test-scenario   # webui/app YAML-driven scenario tests (required)
just webui-test-e2e        # Playwright E2E (webui/e2e-tests/start-servers.sh)
just webui-test-a11y       # axe-core WCAG AA
just webui-test-perf       # Core Web Vitals
just webui-test-all        # everything above
```

E2E/perf drive a real Chromium via Playwright and a Rust mock server
(`cargo build -p ah-rest-server --bin mock_server`). In headless Nix
environments wrap them in a virtual framebuffer:

```bash
just webui-install-browsers   # one-time Playwright browser install
./scripts/xvfb-run-test.sh bash -c "cd webui/e2e-tests && ./start-servers.sh"
```

The CI workflow currently marks E2E/perf `continue-on-error` pending a Nix
Chromium fix (PR #310). That is a CI infrastructure allowance, **not**
permission to leave product-level E2E failures unfixed. If a Playwright test
fails for a product reason (wrong DOM, broken route, bad contract), fix the
product. See [running-gui-tests.md](./running-gui-tests.md),
[Playwright-Development-Guide.md](../Playwright-Development-Guide.md), and
[wayland-headless-recording-issue.md](./wayland-headless-recording-issue.md).

### 3. Electron GUI — Playwright unit + integration

Mirrors `.github/workflows/electron-tests.yml`.

```bash
just electron-test           # unit + electron projects (build:dev first)
just electron-test-unit      # adapters / RPC / pure unit (no app launch)
just electron-test-integration   # launches Electron + mock WebUI server
just electron-test-mock      # ELECTRON_TEST_MODE=mock, Node mock server
just electron-test-production    # bundle layout: Electron spawns `ah webui`
just electron-test-all       # unit + integration (CI/full coverage)
just electron-test-xvfb      # wrap the suite in Xvfb for headless hosts
```

Integration tests need a display. On headless Linux use the `-xvfb` variant
(`electron-test-integration-ci` is the CI entry behind `xvfb-run-test.sh`).

### 4. Benchmarks compile/run — `just bench-nim` (and friends)

The benchmark harness must build and execute, even when we don't care about
the timing numbers. `bench-nim` exercises a full Nim compiler bootstrap
inside the AgentFS/sandbox matrix — it's the canonical "does the benchmark
runner still compile and drive a real workload" check.

```bash
just bench-nim                # Nim bootstrap across the FS/sandbox matrix
just bench-ah-ci              # ~2 min CI-tier benches (lua, synthetic r/w)
just bench-providers          # provider availability sanity
```

`bench-nim` clones Nim's csources and runs `koch boot` — expect 5–15 min cold
and significant disk. A failure here is usually the harness
(`bench/ah_bench.py`, `bench/scripts/builtin/bench-nim-bootstrap.sh`) or a
missing sandbox prerequisite, not Nim itself.

When `bench-nim` exposes a sandbox or AgentFS issue, do not iterate primarily
inside the full benchmark. First reduce the behavior to a standalone
regression in the E2E sandbox tests or the AgentFS test suites. A focused test
has a much shorter cycle time, gives a clearer failure, and is the right place
to prove the product behavior. Re-run `bench-nim` after the narrow regression
passes to confirm the real workload is also fixed.

Useful homes for those narrow regressions:

- E2E sandbox scenario tests:
  `tests/e2e-tests/acp-client-runs-scenario/tests/`
- E2E sandbox scenario definitions:
  `tests/e2e-tests/acp-client-runs-scenario/scenarios/`
- AH CLI sandbox + AgentFS workspace tests:
  `crates/ah-cli/tests/sandbox_workspace_agentfs_linux.rs`,
  `crates/ah-cli/tests/sandbox_workspace_agentfs.rs`,
  `crates/ah-cli/tests/sandbox_workspace_agentfs_macos.rs`, and
  `crates/ah-cli/tests/sandbox_workspace_agentfs_windows.rs`
- AgentFS E2E crate: `crates/agentfs-e2e-tests/src/`
- AgentFS core behavior tests:
  `crates/agentfs-core/src/tests/` and
  `crates/agentfs-core/src/test_*.rs`
- AgentFS FUSE host integration tests:
  `crates/agentfs-fuse-host/tests/`

## Working a Failure to Root Cause

1. **Reproduce in isolation.** Narrow to the single failing test
   (`just test-rust-single <name>`, a single Playwright `--grep`, a single
   vitest file). For benchmark failures, especially `bench-nim`, first
   translate the observed failure into a small E2E sandbox or AgentFS
   regression test before cycling on the full benchmark. Confirm the narrow
   case fails deterministically.
2. **Read the assertion and the spec.** Find what the test claims and check
   it against `specs/`. Decide: is the _test_ wrong (asserting something the
   spec doesn't require) or is the _product_ wrong (violating the spec)? Fix
   whichever is actually wrong. If the test is wrong, the corrected assertion
   must still be grounded in the spec, not in current output.
3. **Distinguish flake from defect.** Re-run a few times. A genuine flake
   (ordering, timing, port collision) is a harness bug to fix —
   see [how-to-solve-test-concurrency-issues.md](./how-to-solve-test-concurrency-issues.md)
   — not a reason to retry until green.
4. **Fix the cause, re-run the narrow case, then re-run the whole suite** to
   confirm no regression elsewhere.
5. **Publish every confirmed improvement immediately** (see
   [Publishing Confirmed Improvements](#publishing-confirmed-improvements)).
   As soon as the status quo is verified to be better — some previously
   failing tests now pass, and no new regressions were introduced — commit
   the fix and advance all release branches to that commit. Do this
   incrementally, after each confirmed step, not only at the very end.
6. **Never** resolve a failure by skipping, ignoring, loosening, or deleting.

## Publishing Confirmed Improvements

Fixing tests is incremental. Every time you confirm the status quo has
genuinely improved — **one or more previously failing tests now pass _and_ no
new regressions were introduced** — treat that as a checkpoint to publish, not
a private milestone to sit on. Don't batch a day's worth of fixes into a single
end-of-session push; the longer a confirmed improvement stays only on your
working branch, the more the release branches drift and the harder the eventual
merge becomes.

The rule: after each confirmed improvement, **`dev`, `agents`, `main`, and
`agent-dev` must all point at the same commit** — the commit that contains your
fix. Advance them together, merging where a fast-forward isn't possible.

1. **Confirm the improvement.** Re-run the narrow case and the relevant suite.
   Compare the skip report (`.ci-skipped-tests/`) before and after to prove you
   added no skips. Only proceed once "more passing, nothing newly broken" is
   established — never push to make a _suspected_ improvement disappear.
2. **Commit the fix** with a root-cause explanation in the message.
3. **Bring the four branches to one commit.** From the branch holding your
   verified commit (call it `$FIX`):

   ```bash
   git fetch --all --prune
   FIX=$(git rev-parse HEAD)        # the verified commit

   for b in dev agents main agent-dev; do
     git checkout "$b"
     git pull --ff-only 2>/dev/null || true   # sync with upstream first
     # Advance this branch to the fix. Fast-forward if possible…
     git merge --ff-only "$FIX" 2>/dev/null \
       || git merge --no-edit "$FIX"          # …otherwise create a merge commit
   done
   ```

   If a `merge` surfaces conflicts, resolve them so the branch still contains
   the fix and still builds/tests clean — do **not** drop the fix to make the
   merge trivial, and do **not** discard unrelated sibling-repo or branch work
   you didn't author (see the workspace publication-boundary rules).

4. **Converge to a single tip.** After all four branches contain the fix,
   confirm they agree:

   ```bash
   for b in dev agents main agent-dev; do echo "$b $(git rev-parse "$b")"; done
   ```

   If merge commits left them at different SHAs, fast-forward the laggards onto
   the most-advanced branch (or merge so they converge) until all four print
   the **same** commit.

5. **Push all four.**

   ```bash
   git push origin dev agents main agent-dev
   ```

   Pushing is the reproducibility boundary (the pre-push hook checks sibling
   repos are clean and published, and that the workspace lock is current).
   Resolve those gates honestly rather than bypassing them.

If you cannot reach the "same commit" state without weakening the fix,
discarding others' work, or papering over a conflict — stop and escalate, just
as you would for a test you can't fix without disabling it.

## Definition of Done

- `prek run --all-files` exits clean.
- `just test-rust` is green with no newly-skipped tests (compare the
  `.ci-skipped-tests/` report before and after — your change must not add
  skips).
- `just webui-test-unit`, `just webui-test-scenario`, and the E2E suite pass
  for product reasons (not via `continue-on-error`).
- `just electron-test-all` passes.
- `just bench-nim` builds and runs its workload to completion.
- Every fix has a root-cause explanation, and no assertion was weakened or
  disabled to get there.
- Every confirmed improvement was published as it landed, leaving `dev`,
  `agents`, `main`, and `agent-dev` all pointing at the same commit (see
  [Publishing Confirmed Improvements](#publishing-confirmed-improvements)).

## Related Guides

- [how-to-fix-CI-issues.md](./how-to-fix-CI-issues.md)
- [how-to-fix-pre-commit-issues.md](./how-to-fix-pre-commit-issues.md)
- [how-to-skip-tests-in-CI.md](./how-to-skip-tests-in-CI.md) — when a skip is
  legitimately allowed (and why it isn't a fix for a real failure)
- [how-to-solve-test-concurrency-issues.md](./how-to-solve-test-concurrency-issues.md)
- [running-gui-tests.md](./running-gui-tests.md)
- [Designing-Automated-Tests.md](./Designing-Automated-Tests.md)
- [how-to-work-with-junit-output.md](./how-to-work-with-junit-output.md)
