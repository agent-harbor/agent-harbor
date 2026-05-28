# Threading Model

<!-- cspell:words filterset interruptible -->

This document defines the project-wide convention for spawning OS threads and
Tokio tasks in the `agent-harbor` Rust codebase. Every callsite of
`std::thread::spawn`, `tokio::spawn`, `Handle::spawn`, `task::spawn_blocking`,
or any other thread/task-spawning primitive MUST carry an `ah-thread:`
annotation block.

## Why

Untracked background work is a frequent source of test leaks, shutdown hangs,
and "ghost" CPU/IO during nominally-idle phases. A consistent leading token
(`ah-thread:`) makes the entire threading model grep-able
(`git grep -nE 'ah-thread:'`) so any reviewer can audit it in one pass, and so
missing annotations are detectable by tooling.

## The annotation

Immediately above every spawn callsite, write a Rust line-comment block of the
form:

```rust
// ah-thread:
//   purpose:     why this work needs its own thread/task at all.
//   alternatives: what synchronous / single-runtime alternatives were
//                 considered and why this won.
//   lifetime:    one-shot | daemon (app-lifetime) | bounded retry | per-request | etc.
//   termination: concrete: "joined on Drop via <field>", "aborted on Drop via
//                <field>", "cooperative cancellation via <CancellationToken /
//                AtomicBool>", "let the OS terminate at app exit; component
//                spec X.Y documents the rationale", etc.
//   spec:        link to the component architecture doc, if any.
```

All five keys are required. If a key genuinely does not apply, write `n/a`
followed by a one-sentence justification. Multi-line values are allowed; keep
them indented under the key for readability.

## Rules

1. **Every spawn site is annotated.** This includes `std::thread::spawn`,
   `std::thread::Builder::*::spawn`, `tokio::spawn`, `tokio::task::spawn_*`,
   `runtime::Handle::spawn*`, and any helper that wraps them.
2. **The owner must be able to terminate the work.** If `termination` is
   anything other than `"let the OS terminate at app exit"`, the spawning
   component MUST own a handle (`std::thread::JoinHandle`,
   `tokio::task::JoinHandle`, `AbortHandle`, `CancellationToken`, etc.) in a
   field, and its `Drop` (or an explicit `shutdown`/`stop` method) MUST act on
   that handle.
3. **Drop-driven termination is bounded.** A `Drop` that joins a worker MUST
   use a timeout (typically a few seconds) and emit a `tracing::warn!` if the
   timeout is exceeded. Drop must never block forever.
4. **One-shot workers count.** Even work that "obviously" finishes quickly
   must be join-able by its owner; tests run with leak detection
   (e.g. `cargo-nextest`) will surface anything that escapes.
5. **Per-component docs link here.** Component architecture docs under
   `specs/Public/` and `specs/Internal/` should reference this file and list
   their spawn sites by purpose / lifetime / termination.

## Worked example

```rust
pub struct DefaultWorkspaceTermsEnumerator {
    files_enumerator: Arc<dyn WorkspaceFilesEnumerator>,
    max_terms: usize,
    state: Arc<RwLock<TermsState>>,
    /// JoinHandle for the fallback `std::thread` indexer. `None` when the
    /// current-tokio-runtime path was taken instead.
    indexing_thread: Mutex<Option<std::thread::JoinHandle<()>>>,
    /// AbortHandle for the tokio-task indexer. `None` when the fallback
    /// `std::thread` path was taken instead.
    indexing_task: Mutex<Option<tokio::task::AbortHandle>>,
}

impl DefaultWorkspaceTermsEnumerator {
    fn spawn_refresh(&self) {
        // ... build `indexing_future` ...

        if let Ok(handle) = Handle::try_current() {
            // ah-thread:
            //   purpose:     build the workspace prefix-search index off the
            //                UI / request thread so the TUI stays responsive.
            //   alternatives: synchronous build on first lookup was rejected
            //                because a cold large repo (>100k files) would
            //                stall the first keystroke by seconds.
            //   lifetime:    one-shot per refresh request.
            //   termination: aborted on Drop via `indexing_task`. The tokio
            //                runtime would also stop the task at shutdown,
            //                but explicit abort guarantees no spurious work
            //                outlives the enumerator under nextest leak
            //                detection.
            //   spec:        crates/ah-core/src/workspace_terms_enumerator.rs
            let join = handle.spawn(indexing_future);
            *self.indexing_task.lock().expect("lock poisoned") = Some(join.abort_handle());
        } else {
            // ah-thread:
            //   purpose:     same as the tokio branch: build the index off
            //                the calling thread. Used when no tokio runtime
            //                is current (CLI bootstrap, unit tests without
            //                #[tokio::test]).
            //   alternatives: synchronous build rejected for the same reason
            //                as above; reusing a global runtime rejected to
            //                avoid forcing a process-wide tokio dependency.
            //   lifetime:    one-shot per refresh request.
            //   termination: joined on Drop via `indexing_thread` with a
            //                5-second timeout (then `tracing::warn!`).
            //   spec:        crates/ah-core/src/workspace_terms_enumerator.rs
            let join = std::thread::spawn(move || {
                if let Ok(runtime) = TokioBuilder::new_current_thread().enable_all().build() {
                    runtime.block_on(indexing_future);
                }
            });
            *self.indexing_thread.lock().expect("lock poisoned") = Some(join);
        }
    }
}

impl Drop for DefaultWorkspaceTermsEnumerator {
    fn drop(&mut self) {
        if let Some(abort) = self.indexing_task.lock().expect("lock poisoned").take() {
            abort.abort();
        }
        if let Some(join) = self.indexing_thread.lock().expect("lock poisoned").take() {
            // bounded wait; see standard rule (3).
            let deadline = Instant::now() + Duration::from_secs(5);
            while !join.is_finished() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(25));
            }
            if !join.is_finished() {
                tracing::warn!(
                    "DefaultWorkspaceTermsEnumerator indexer did not finish within 5s on Drop"
                );
            } else {
                let _ = join.join();
            }
        }
    }
}
```

## Termination strategies and test interaction

The four valid values for `termination:` each map to a specific contract under
[`cargo-nextest`'s leak detection](https://nexte.st/docs/features/leaky-tests/),
which the project uses as the enforcement signal for unowned background work.

### 1. `joined on Drop via <field>`

Owner stores a `JoinHandle`; `Drop` blocks until the worker finishes (bounded
per Rule 3). The worker is gone before the test function returns, so nextest
sees no leak. This is the default and preferred strategy for _bounded-finite_
workers like the workspace-terms indexer above. **No LEAK marker.**

### 2. `aborted on Drop via <field>` / `cooperative cancellation via <token>`

Owner stores a `tokio::task::AbortHandle` or signals via a `CancellationToken`
/ `AtomicBool`. The worker observes the signal and exits promptly; `Drop` then
joins. Faster than waiting for natural completion when the work is
interruptible. **No LEAK marker.**

### 3. `bounded_finite, relies on leak-timeout`

For one-shot work whose maximum duration is known to be small AND whose owner
deliberately does not store a join handle. The per-filterset
[`leak-timeout`](https://nexte.st/docs/configuration/reference/) in
`.config/nextest.toml` MUST be set generously above the worker's documented max
duration, and the `ah-thread:` block MUST name the upper bound so reviewers can
sanity-check the timeout. **No LEAK marker** as long as the worker really does
finish within the timeout. Strategies 1 and 2 are usually cleaner; use this
only when wiring a handle would be disproportionate to the work.

### 4. `let the OS terminate at app exit` — the `os_at_exit` model

For threads/tasks that legitimately live for the app's lifetime and where
**fast shutdown is a feature** — e.g., a tray-icon poll loop, a metrics
emitter, a background watcher whose graceful drain isn't worth the latency at
exit. The OS reaps the thread when the process exits. This is a first-class
strategy, not an exception to Rule 2; Rule 2's `"let the OS terminate at app
exit"` carve-out makes it explicit.

Using it requires:

- The `ah-thread:` block's `spec:` field MUST link to the spec section that
  justifies fast shutdown over graceful drain.
- An entry in `.config/nextest.toml` MUST set a per-filterset `leak-timeout`
  for the tests that exercise this code path. The entry MUST carry a comment
  pointing back at the `ah-thread:` site:

  ```toml
  # ah-thread os_at_exit: crates/<crate>/src/<file>.rs:<line>
  # The daemon documented at the site above lives for the app's lifetime by
  # design. The LEAK marker that nextest emits for tests in this filterset is
  # expected and informational.
  [[profile.default.overrides]]
  filter = 'package(some-crate) & test(/daemon_thread_/)'
  leak-timeout = "1s"
  ```

  `leak-timeout` here only controls the wait period; nextest has **no
  documented mechanism to fully suppress the LEAK marker** (per the
  [leaky-tests reference](https://nexte.st/docs/features/leaky-tests/), the
  only documented `result` value is `"fail"`, which escalates the marker to a
  test failure — the opposite of what we want). The default keeps the marker
  as a pass-with-warning.

- The LEAK marker on these tests is **accepted, not silenced**. It is the
  visible cue that this test exercises an `os_at_exit` code path. CI may grep
  observed LEAK markers and require each one to map to an
  `ah-thread: ... termination: ... os_at_exit` site somewhere in the test's
  reachable code; any unexplained marker is a real defect, not noise.

## Picking a strategy

| Situation                                                   | Strategy                                            |
| ----------------------------------------------------------- | --------------------------------------------------- |
| `Drop` joining the worker is acceptably fast                | **1 — joined on Drop**                              |
| Worker may take long but is interruptible                   | **2 — aborted / cooperative cancellation**          |
| Small one-shot work, wiring a handle is disproportionate    | **3 — `bounded_finite` with `leak-timeout` margin** |
| True daemon, fast shutdown matters more than graceful drain | **4 — `os_at_exit`, accept LEAK marker**            |

## Enforcement

- Reviewers MUST reject diffs that introduce a spawn site without an
  `ah-thread:` block.
- A future lint can grep for unannotated callsites; the consistent token is
  designed to make that lint trivial to write.
- A CI check should walk the latest full-suite output for `LEAK` markers and
  verify each one corresponds to an `os_at_exit` site with a `.config/nextest.toml`
  override referencing it. Unexplained markers fail the check.
