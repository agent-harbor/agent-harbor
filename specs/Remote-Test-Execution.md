---
title: Remote Test Execution
status: proposed
last_updated: 2026-11-03
---

# Remote Test Execution

> **Status:** ☐ Proposed, 2026-11-02. Nothing here is implemented. The
> authoritative requirements below were stated by the operator on 2026-11-02 and
> become authoritative when the developer confirms them
> ([Spec-Driven-Development](../ah-lib/guides/Spec-Driven-Development.md#authoritative-requirements-vs-design)).
> Design choices awaiting the operator are listed in
> [Open decisions](#open-decisions).

## Overview

A user who follows agent sessions from a graphical front-end (the WebUI, the
TUI, or a front-end application built on Agent Harbor's REST API) sees the tests
a session's branch changed or added, and runs any of them — one test, a file, or
the branch's whole set — on one or more platforms, optionally **recorded** so the
run can be replayed and traced. The front-end never runs the tests itself: it
sends Agent Harbor an **intent** (these tests, at this revision, on these
platforms, recorded or not), and Agent Harbor hands the intent to an **execution
backend** that can satisfy it. Two backends are planned: Agent Harbor's own
executors, and Reprobuild's distributed build-and-test fleet.

What a test is, how it is discovered, run and recorded, and how a recording is
replayed, is the business of a **test runner**, which an
[extension](Extensions.md) contributes. Agent Harbor defines the contract a
runner implements and the events every runner emits; it does not depend on any
particular runner.

## Authoritative Requirements

### RTX-AREQ1: Front-ends do no test work

☐ Proposed. Running, discovering and recording tests, and replaying their
recordings, use no CPU on the machine the user's front-end runs on beyond
rendering the results. Why: the operator wants UX surfaces free of load so they
stay responsive. Observed: a full-branch run requested from a front-end on a
laptop shows no test, compiler or recorder process on that laptop.

### RTX-AREQ2: A test runs where it can, not where the code was written

☐ Proposed. A test can be run on any platform the fleet offers (operating system,
architecture, other required features), including several at once, independently
of the executor where the agent wrote the code. Why: tests may exist for several
operating systems. Observed: a test of a branch developed on a Linux executor is
run on macOS and Windows from one request, and the results show per platform.

### RTX-AREQ3: Execution backends are pluggable

☐ Proposed. What the front-end asks for is an intent; how it is carried out is
the business of a backend chosen by Agent Harbor. A new backend is added without
changing any front-end. Reprobuild and Agent Harbor's executors are the first
two. Why: the operator wants several implementations behind the same UI,
Reprobuild being the more efficient one. Observed: the same request from the same
front-end is served by either backend, selected by configuration, with the same
results shown.

### RTX-AREQ4: Every test in a change can be run and traced from the change view

☐ Proposed. In the Tests section of a session's changes (the review record's
Tests tab, [WebUI-PRD.md](WebUI-PRD.md), and the equivalent view of any other
front-end), each test has Run and Record actions per platform, and a recorded run
opens its recording. Why: the operator wants tests enhanced with recordings,
runnable individually and traceable. Observed: clicking Record on a failing test
shows the run's progress and then an action that opens the replay.

## Model

| Term                | Meaning                                                                                                                                                                             |
| ------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **Test source**     | What to test: a session (its branch head), or a repository and an exact commit. Resolved to `{repo, commit}` before a backend sees it ([Source](#source)).                          |
| **Test runner**     | An extension-contributed provider that discovers, runs and optionally records tests on an executor, and may offer a replay host for its recordings ([Test Runners](#test-runners)). |
| **Test id**         | `<runner>/<runner-defined id>`, stable across platforms. Agent Harbor treats the part after the runner prefix as opaque; the runner maps it to its own selector.                    |
| **Platform**        | A set of executor features, at minimum `os.*` and an architecture ([Executor-Enrollment.md](Executor-Enrollment.md), feature descriptors).                                          |
| **Test run**        | One request: a source, a selection of test ids (or "all"), platforms, a record mode. Has an id and a state.                                                                         |
| **Platform run**    | The part of a test run on one platform, assigned to exactly one backend. A test run with three platforms has three platform runs, possibly on different backends.                   |
| **Trace**           | A recording of a test's execution made by a runner's recorder. Distinct from Agent Harbor's terminal recordings ([Command-Execution-Tracing.md](Command-Execution-Tracing.md)).     |
| **Trace reference** | A portable URL naming a trace ([Traces](#traces)); never a filesystem path.                                                                                                         |

## REST Surface

Serves: RTX-AREQ1, RTX-AREQ2, RTX-AREQ4.

| Method and path                                | Purpose                                                                                                               |
| ---------------------------------------------- | --------------------------------------------------------------------------------------------------------------------- |
| `GET /api/v1/test-platforms`                   | Platforms currently offered, each with the backends and runners that can serve it and whether they can record.        |
| `GET /api/v1/test-catalog?source=…&platform=…` | The test catalog of a source, discovered on an executor ([Catalog](#catalog)). Cached per `{repo, commit, platform}`. |
| `POST /api/v1/test-runs`                       | Create a test run (body below). Returns the run with its platform runs and their backend assignments.                 |
| `GET /api/v1/test-runs/{id}`                   | The run's state, per platform run, with per-test results so far.                                                      |
| `GET /api/v1/test-runs/{id}/events`            | SSE of the run's [events](#events), `Last-Event-ID` resumable.                                                        |
| `DELETE /api/v1/test-runs/{id}`                | Cancel every platform run still active.                                                                               |
| `GET /api/v1/sessions/{id}/test-runs`          | Test runs whose source is that session; the review record's Tests tab reads it.                                       |

```jsonc
// POST /api/v1/test-runs
{
  "source": { "sessionId": "ses-…" }, // or { "repo": "…", "commit": "…" }
  "tests": ["<runner>/<id>"], // or "all"
  "platforms": [
    { "features": ["os.linux", "arch.x86_64"] },
    { "features": ["os.macos", "arch.aarch64"] },
  ],
  "record": "none", // "none" | "failing" | "all"
  "reuse": "certified", // "certified" | "never" (see Reuse)
  "backend": null, // optional override; normally chosen by AH
}
```

A request whose platform no backend can serve is refused with `409` naming the
platform and what is missing, as a fleet shape that cannot be met is
([Multi-OS-Testing.md](Multi-OS-Testing.md)). A request to record on a platform
where no runner can record is refused for that platform with the reason, never
silently run unrecorded.

## Events

Serves: RTX-AREQ3, RTX-AREQ4.

Agent Harbor owns one event schema for test runs, version 1, defined in the
Agent Harbor REST contract. Every runner and every backend emits it; front-ends
consume only it.

| Kind               | Carries                                                                        |
| ------------------ | ------------------------------------------------------------------------------ |
| `run-started`      | the platform run, its backend and runner                                       |
| `test-started`     | test id                                                                        |
| `output`           | test id, stream, text                                                          |
| `output-truncated` | test id, how many bytes and lines were dropped so far                          |
| `failure`          | test id, message, location when known                                          |
| `test-finished`    | test id, status (`passed`, `failed`, `skipped`, `errored`), duration, `reused` |
| `trace-started`    | test id, recorder                                                              |
| `trace-created`    | test id, trace reference                                                       |
| `run-finished`     | totals, or the cancellation                                                    |
| `diagnostic`       | a runner or backend message not tied to one test                               |

Every event carries an `id` that increases within its test run. The server
stores a run's events with the run, before it relays them, and keeps them as
long as the run; `Last-Event-ID` resumes from that store, across server
restarts, with no gap or duplicate
([REST-Service/API.md](REST-Service/API.md) resumes session streams the same
way) (☐ Proposed 2026-11-30).

Output is the exception to "as long as the run". The server keeps the last part of each
test's output, up to a fixed number of bytes and lines, and drops the oldest `output` events
first. It then stores and sends an `output-truncated` event, with an id of its own and the totals
dropped so far, and keeps only the newest one per test. A client that resumes from before the
dropped events receives the kept events in id order, that event among them, so it can show that
earlier lines are missing. All other events are kept.
_Design choice, 2026-12-21._ ☐ Proposed, not built.

Every event carries `testRunId`, `platform` (the feature set) and `backend`. A
runner whose native output differs is adapted by its extension, not by Agent
Harbor. A runner that produced a trace as a local file publishes it before
`trace-created` ([Traces](#traces)).

## Catalog

Serves: RTX-AREQ1.

The catalog of a source is produced by the runners' `discover` operation on an
executor that has the source, through the same backend contract as a run. It is
cached per `{repo, commit, platform}`. The front-end never reads source files to
build a catalog. The review record's Tests tab joins the session's milestone
`*** Verification` entries ([Milestones-Files.md](Milestones-Files.md)) with this
catalog by test id, so a verification entry is runnable whenever the catalog
knows its test.

## Test Runners

Serves: RTX-AREQ3.

An extension declares a test runner in its `extension.toml`
([Extensions.md](Extensions.md)): its id (the test-id prefix), the commands an
executor runs to `discover`, `run` and (optionally) `record`, each emitting the
[Events](#events) schema; the platforms and recorders it supports; and,
optionally, a replay host for its traces. A runner for plain `cargo test` or
`pytest` with no recorder is as valid as one with a time-travel recorder.

## Backend Contract

Serves: RTX-AREQ3.

```rust
trait TestExecutionBackend {
    fn id(&self) -> BackendId;
    /// Platforms this backend can serve now, with per-platform abilities.
    async fn capabilities(&self) -> Vec<PlatformCapability>; // features, runners, can_record, recorders, can_reuse, max_parallel
    async fn discover(&self, src: &ResolvedSource, platform: &Platform) -> Result<TestCatalog>;
    /// Start one platform run; events flow until `run-finished` or cancellation.
    async fn run(&self, req: PlatformRunRequest) -> Result<EventStream<TestRunEvent>>;
    /// Reattach to a platform run this backend started: its events after `after`.
    async fn resume(&self, platform_run: PlatformRunId, after: Option<EventId>) -> Result<EventStream<TestRunEvent>>;
    async fn cancel(&self, platform_run: PlatformRunId) -> Result<()>;
}
```

**Run state.** A platform run is `queued`, `running`, `finished`, `cancelled`
or `lost`; a test run is active while any of its platform runs is, and ends
with the last. The server records the platform run, its backend and its
state before it calls `run`. After a restart it calls `resume` for each
platform run it had active, with the last event it stored; a backend that no
longer knows the run, or does not answer within
`[test-execution] reattach-timeout` (default 5 minutes), ends it `lost` with
a `run-finished` that says so. Nothing is rerun by itself. `cancel` is
idempotent: cancelling a run that has already ended changes nothing, and a
run that ends while being cancelled keeps the outcome it reported first
(☐ Proposed 2026-11-30).

**Selection.** For each requested platform Agent Harbor picks a backend: the
request's `backend` if given; else the first backend in the configured preference
order (`[test-execution] backends = ["reprobuild", "ah-executors"]`) whose
capabilities cover the platform, the runners of the selected tests, the record
mode and the confinement of obligation 6. A backend first in the order that does not
cover them is skipped. Selection is recorded on the platform run and shown, so the user can see
which backend ran what.

**Obligations of every backend.**

1. Runs execute in a sandbox with no credentials of the user or the session: the
   code under test was written by an agent ([Sandbox-Profiles.md](Sandbox-Profiles.md)).
2. Events are emitted per test as they happen, not as one batch at the end.
3. A trace is published and referenced by URL before `trace-created`.
4. A cancelled platform run stops its processes and reports `run-finished` with a
   cancellation.
5. Results never depend on state left by an earlier run (fresh checkout or
   snapshot per platform run).
6. The code under test is confined on every platform it runs on (☐ Proposed
   2026-12-21, pending the operator). A backend declares in its capabilities the
   confinement it gives per platform. For code an agent wrote, that confinement is
   at least the sandbox of obligation 1, and no platform lease that carries the
   submitter's or the fleet's own trust runs it. Selection skips a backend that
   cannot declare this for a platform; when no configured backend can, the platform
   run is reported `unavailable` with that reason.

### Backend: Agent Harbor executors

Places one sandbox job per platform run on an enrolled executor whose features
match ([Direct-Sandbox-Launch.md](REST-Service/Direct-Sandbox-Launch.md),
[Executor-Enrollment.md](Executor-Enrollment.md)), with
`startingPoint {repo, ref: commit}`. The job runs the runner's `run` (or `record`)
command for the selection, and its event lines are relayed as the run's events.
Needed beyond today: placing sandbox jobs on enrolled executors (they run only on
the server's own host), streamed job output instead of fetched logs, and macOS
and Windows executors accepting them.

### Backend: Reprobuild

Submits `repro test --on <platform> --tests <ids> --events -` from a submitter
that holds the source ([Source](#source)); Reprobuild runs the runner on its
worker and emits the [Events](#events) schema. Reprobuild's **per-platform test
certificates**, bound to the tested tree, let it answer a test as already passed
on a platform without running it ([Reuse](#reuse)). Needed beyond today in
Reprobuild: the remote goal driver (`repro test --on`), test selection by id,
per-test events and recording.

## Source

Serves: RTX-AREQ2.

A backend receives `{repo, commit}`. For the Agent Harbor executors backend, the
commit must be **fetchable from a remote the executor can reach** (decision D2);
a session whose head is not pushed is refused with a message naming the commit
that is missing from every remote, and the session's delivery can push it. Reprobuild ships the submitter's
working tree itself, so it does not need the push. Workspace snapshots, Mutagen
sync and AgentHarborFS branch sharing
([Cross-Machine-Branch-Sharing.md](AgentHarborFS/Cross-Machine-Branch-Sharing.md))
are later optimisations.

## Traces

Serves: RTX-AREQ1, RTX-AREQ4.

- **Published, not copied.** A trace made on an executor is published to a trace
  store (decision D5) and named by a trace reference: an
  `agent-harbor://trace/<id>` URL with an `https` form every front-end can show
  ([Handling-AH-URL-Scheme.md](Handling-AH-URL-Scheme.md);
  [Communication-Channels.md](Communication-Channels.md) for how surfaces render
  typed links).
- **Replayed remotely.** Opening a trace starts the runner's replay host near the
  trace and connects the front-end's replay client to it, so neither the trace
  nor the replay engine lands on the user's machine (decision D3). Downloading
  is an explicit action.
- **Recordable is a capability.** Which recorders exist depends on the runner and
  the platform, and some traces replay only on certain hosts. A backend's
  capabilities state, per platform and runner, whether it can record and with
  which recorder; a front-end disables Record for a platform that cannot, with
  the reason.

## Reuse

Serves: RTX-AREQ1, RTX-AREQ3.

With `reuse: "certified"` (the default), a test that a backend can prove passed
on that platform at that tree (a Reprobuild test certificate, signed and bound
to its inputs as `reprobuild-specs/Test-Certificates.md` defines; the backend
verifies it before it reports reuse) is reported
`passed` with `reused: true` and the certificate's reference, and is not run. A
recorded request never reuses: a certificate has no trace. `reuse: "never"`
always runs.

A certificate is verified against the **certificate key store** (☐ Proposed
2026-12-21, pending the operator): the public keys the
operator has registered for certificates (`[test-execution] certificate-keys`). Each
key records the repositories and platforms it may attest and its **class**. A key of
a developer's own machine and a key of a controlled build host are different
classes, and `[test-execution] reuse-key-classes` lists the classes whose
certificates may be reused; the default is the controlled class only. A certificate
signed by a key outside the store, or outside that key's repositories and platforms,
is not reused, and the test runs. A certificate is matched to a test by the request's
test id, the tree id, the platform and the runner, and each of these must be a field
the certificate's signature covers; a certificate for another id, tree, platform or
runner is not reused. Removing a key from the store ends the reuse of every
certificate it signed. The reuse report carries the key id beside the certificate's
reference.

## Front-ends

- The review record's Tests tab (WebUI) lists the session's tests with
  per-platform status, Run and Record actions, and the backend that served each
  result. Other front-ends show the same through the REST surface above.
- Headless tests of front-ends drive them with fleet scenarios served by the mock
  server ([Scenario-Format.md](Scenario-Format.md)).

## Current State

| Piece                                                      | State                                                                                       |
| ---------------------------------------------------------- | ------------------------------------------------------------------------------------------- |
| Placement by OS feature, `GET /api/v1/executors?features=` | Implemented for sessions ([Executor-Enrollment.md](Executor-Enrollment.md))                 |
| Sandbox jobs with `startingPoint {repo, ref}`              | On the server's own host (`local-sandbox`) and `cloud-vm`; `vm` answers 501; logs fetched   |
| Leader/follower command fan-out (`ah agent followers run`) | Partial: mock by default, whole-output results ([Multi-OS-Testing.md](Multi-OS-Testing.md)) |
| Test-run REST types, backend trait, runner declaration     | Not found                                                                                   |
| Reprobuild remote test (`repro test --on`)                 | Worker side implemented; the remote goal driver is pending                                  |
| Recording tests on an executor                             | Not found in either backend                                                                 |
| Remote replay of published traces                          | Not found                                                                                   |

## Open Decisions

| #   | Question                                                 | Proposed answer                                                            |
| --- | -------------------------------------------------------- | -------------------------------------------------------------------------- |
| D1  | Where does backend selection live?                       | On the Agent Harbor server; front-ends see intents only                    |
| D2  | What must hold for a source on the AH executors backend? | Its commit is fetchable from a remote the executor can reach               |
| D3  | Do traces replay remotely by default?                    | Yes, through the runner's replay host; download on request                 |
| D4  | Does Agent Harbor own the test-run event schema?         | Yes, version 1 above; runners adapt to it                                  |
| D5  | Where are traces published?                              | Open: an Agent Harbor trace store, or a store the runner's extension names |

## Related Specifications

- [Multi-OS-Testing.md](Multi-OS-Testing.md), [Executor-Enrollment.md](Executor-Enrollment.md),
  [REST-Service/Direct-Sandbox-Launch.md](REST-Service/Direct-Sandbox-Launch.md)
- [Extensions.md](Extensions.md) (extension-contributed test runners)
- [Milestones-Files.md](Milestones-Files.md) (verification entries, review record),
  [WebUI-PRD.md](WebUI-PRD.md) (review sidebar)
- [Command-Execution-Tracing.md](Command-Execution-Tracing.md) (terminal recordings,
  distinct from traces)
- [Scenario-Format.md](Scenario-Format.md), [Mock-Server-Design.md](Mock-Server-Design.md)
- [Handling-AH-URL-Scheme.md](Handling-AH-URL-Scheme.md)
