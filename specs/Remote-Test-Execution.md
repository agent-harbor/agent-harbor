---
title: Remote Test Execution
status: proposed
last_updated: 2026-12-10
---

# Remote Test Execution

> **Status:** ☐ Proposed, 2026-11-02. Nothing here is implemented. The
> authoritative requirements below were stated by the operator on 2026-11-02 and
> become authoritative when the developer confirms them
> ([Spec-Driven-Development](../ah-lib/guides/Spec-Driven-Development.md#authoritative-requirements-vs-design)).
> Design choices awaiting the operator are listed in
> [Open decisions](#open-decisions). The security amendments of 2026-12-10
> (☐ Proposed) require an isolating [backend profile](#backend-profile) and a
> pinned [verification store](#verification-store) for reuse; see
> [Threats](#threats).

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
Since 2026-12-10 (☐ Proposed) a platform is offered only where a backend's
[profile](#backend-profile) there isolates, so this is observed on macOS and
Windows only once one does (decision D8).

### RTX-AREQ3: Execution backends are pluggable

☐ Proposed. What the front-end asks for is an intent; how it is carried out is
the business of a backend chosen by Agent Harbor. A new backend is added without
changing any front-end. Reprobuild and Agent Harbor's executors are the first
two. Why: the operator wants several implementations behind the same UI,
Reprobuild being the more efficient one. Observed: the same request from the same
front-end is served by either backend, selected by configuration, with the same
results shown. Since 2026-12-10 (☐ Proposed) that holds on a platform both
backends serve with an isolating [profile](#backend-profile); Reprobuild has
none yet ([Lease profile](#lease-profile), decision D8).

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
| `GET /api/v1/test-platforms`                   | Platforms currently offered, each with the backends that serve it: their profile, runners, recording and reuse.       |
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
  "reuse": "certified", // "certified" | "never" (see Reuse: no pinned store, no reuse)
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

| Kind            | Carries                                                                        |
| --------------- | ------------------------------------------------------------------------------ |
| `run-started`   | the platform run, its backend and runner                                       |
| `test-started`  | test id                                                                        |
| `output`        | test id, stream, text                                                          |
| `failure`       | test id, message, location when known                                          |
| `test-finished` | test id, status (`passed`, `failed`, `skipped`, `errored`), duration, `reused` |
| `trace-started` | test id, recorder                                                              |
| `trace-created` | test id, trace reference                                                       |
| `run-finished`  | totals, or the cancellation                                                    |
| `diagnostic`    | a runner, backend or Agent Harbor message not tied to one test                 |

Every event carries an `id` that increases within its test run. The server
stores a run's events with the run, before it relays them, and keeps them as
long as the run; `Last-Event-ID` resumes from that store, across server
restarts, with no gap or duplicate
([REST-Service/API.md](REST-Service/API.md) resumes session streams the same
way) (☐ Proposed 2026-11-30).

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
    async fn capabilities(&self) -> Vec<PlatformCapability>; // features, profile, runners, can_record, recorders, can_reuse, max_parallel
    async fn discover(&self, src: &ResolvedSource, platform: &Platform) -> Result<TestCatalog>;
    /// Certificates this backend holds for these tests at this source; Agent Harbor verifies them (Reuse).
    async fn certificates(&self, src: &ResolvedSource, platform: &Platform, tests: &[TestId]) -> Result<Vec<TestCertificate>>;
    /// Start one platform run; events flow until `run-finished` or cancellation.
    /// It runs every test it is given: a backend never reuses by itself (Reuse).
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
capabilities cover the platform with an isolating
[backend profile](#backend-profile), the runners of the selected tests and the
record mode. Neither that order nor a request's `backend` places a run where the
profile does not isolate: a request whose `backend` cannot serve a platform with
an isolating profile is refused for that platform with `409`, as a platform no
backend can serve is (☐ Proposed 2026-12-10). Selection is recorded on the
platform run and shown, so the user can see which backend ran what.

**Obligations of every backend.**

1. Runs execute in a sandbox with no credentials of the user or the session,
   from which the code under test reaches no key or credential of the worker
   that runs it either: that code was written by an agent
   ([Sandbox-Profiles.md](Sandbox-Profiles.md), [Backend profile](#backend-profile);
   ☐ Proposed 2026-12-10 for the worker's keys).
2. Events are emitted per test as they happen, not as one batch at the end.
3. A trace is published and referenced by URL before `trace-created`.
4. A cancelled platform run stops its processes and reports `run-finished` with a
   cancellation.
5. Results never depend on state left by an earlier run (fresh checkout or
   snapshot per platform run).

### Backend profile

☐ Proposed 2026-12-10. A backend's **profile** on a platform is the isolation
its runs get there: the Agent Harbor sandbox profile of the executor's job
([Sandbox-Profiles.md](Sandbox-Profiles.md)), or the trust profile of the
Reprobuild lease that runs the test ([Lease profile](#lease-profile)). A profile
**isolates** when the code under test, which an agent wrote, reaches no
credential of the user or the session and no key or credential of the worker,
including the key that signs what the worker reports (obligation 1). That is
shown, not assumed: a probe run under the profile on that platform tries to
reach each of them, and reaches none. A profile with no passing probe on a
platform does not isolate there.

- A backend's capabilities include a platform only where its profile there
  isolates, and name that profile; `GET /api/v1/test-platforms` shows it per
  backend.
- Agent Harbor never falls back to a profile that does not isolate, neither by
  the configured order nor at a request's `backend`. A platform that no
  configured backend serves with an isolating profile is refused with `409`,
  naming the platform and the missing isolating profile.
- Until Reprobuild offers an isolating lease on macOS and Windows, test runs on
  those platforms come only from a backend whose own profile there passes the
  probe, or are refused. Agent Harbor's sandboxes there have not been measured
  either ([Sandbox-Profiles.md](Sandbox-Profiles.md) records no measured
  Seatbelt profile or VM container), so those runs are refused until one
  passes (decision D8).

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
worker, in a lease of an isolating trust profile ([Lease profile](#lease-profile)),
and emits the [Events](#events) schema. Reprobuild's **per-platform test
certificates**, bound to the tested tree, let Agent Harbor answer a test as
already passed on a platform without running it, once the certificate verifies
against the [verification store](#verification-store) ([Reuse](#reuse)). Needed
beyond today in Reprobuild: the remote goal driver (`repro test --on`), test
selection by id, per-test events, recording, and a goal that requires an
isolating lease profile and reports the profile of the worker that ran it, in
its events and in its certificates.

#### Lease profile

☐ Proposed 2026-12-10. Reprobuild enrolls each worker under a trust profile
(`reprobuild-pm` repository, `spec/Distributed-Execution-Threat-Model.md`, at
`56b9e70e`). Its default, `trusted`, is for a fleet whose single owner writes
all the software built on it: it confines an action for correctness, and it
documents hostile code as a limit. Its macOS and Windows leases do not isolate
the code they run, and on Windows that code can read the worker's host key.
The opt-in `hardened` profile is to isolate that code, with a signer separate
from the lease and VM isolation on macOS and Windows, where its leases are
refused until a VM-grade boundary exists; its controls against hostile code, and
the probes that would show them, are Reprobuild's Distributed-Execution M8 work.
The code under test here was written by an agent, so the Reprobuild backend:

- submits only goals that require a lease profile that isolates on the
  platform ([Backend profile](#backend-profile)), and uses no worker enrolled
  under the `trusted` profile, whatever Reprobuild's default is;
- includes a platform in its capabilities only while a worker enrolled under
  such a profile serves it, so it offers no platform yet: `hardened` has passed
  the probe on none;
- offers no macOS or Windows platform until Reprobuild provides an isolating
  lease there, so a macOS or Windows platform run goes to another backend that
  serves it with an isolating profile, or is refused with `409`.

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
to its inputs as `reprobuild-specs/Test-Certificates.md` defines) is reported
`passed` with `reused: true` and the certificate's reference, and is not run,
but only once Agent Harbor has verified the certificate against the
[verification store](#verification-store); with no such store, nothing is
reused. A recorded request never reuses: a certificate has no trace.
`reuse: "never"` always runs.

### Verification store

☐ Proposed 2026-12-10. A certificate proves a pass only against keys that no
agent session can add to or use. Reprobuild verifies a certificate against a
registered-keys store (allowed signers, with rotation and revocation), and its
verifiers, `repro certify --verify` among them, read the tested workspace's own
store by default (`.repro/workspace/certificates/registered-keys.toml`). An
agent session can write its workspace, so it can register a key of its own
there, sign a certificate with it and manufacture "passed, reused". Therefore:

- **Named and pinned.** Agent Harbor verifies certificates against one store
  only: the file named by `[test-execution] certificate-store` in the server's
  configuration, whose contents must match the SHA-256 pinned beside it
  (`certificate-store-sha256`). It never discovers a store, never uses
  Reprobuild's default store, and never reads a store from the tested tree, a
  session's workspace or home, or an executor.
- **Outside the agent's write reach.** No sandbox profile grants a session write
  access to the store ([Sandbox-Profiles.md](Sandbox-Profiles.md)), and only the
  operator changes it; a key rotation or revocation changes the pin with it.
- **Signers no session can reach.** The store registers only the keys of
  signers that no agent session and no code under test can reach: a signer
  separate from the lease that ran the test, as Reprobuild's `hardened` profile
  is to have. A requester's key, a key held in a session's workspace, sandbox,
  home or executor, and the key of a worker whose lease does not isolate
  ([Lease profile](#lease-profile)) are never registered. A certificate is
  reused only when it states that its test ran under a profile that isolates
  on its platform ([Backend profile](#backend-profile)).
- **Verified by Agent Harbor, before dispatch.** Agent Harbor decides reuse
  before it starts a platform run. It asks the backend for the certificates of
  the selected tests (`certificates`, [Backend Contract](#backend-contract)),
  and reuses a test only when its certificate verifies against the store and
  binds that test, that platform and the tree of the resolved source, as
  `reprobuild-specs/Test-Certificates.md` defines the binding. Every other
  test goes to `run`, which runs every test it is given and reuses nothing by
  itself. Agent Harbor takes no `reused` answer from a submitter, a worker, or
  a `repro` that ran in a session's workspace or on its executor.
- **No store, no reuse.** When no store is configured, the file is missing or
  unreadable, or its digest does not match the pin, `reuse: "certified"` reuses
  nothing: every selected test runs and reports `reused: false`, the run carries
  a `diagnostic` that names the cause, and every platform reports
  `can_reuse: false` until a pinned store is configured.

## Front-ends

- The review record's Tests tab (WebUI) lists the session's tests with
  per-platform status, Run and Record actions, and the backend that served each
  result. Other front-ends show the same through the REST surface above.
- Headless tests of front-ends drive them with fleet scenarios served by the mock
  server ([Scenario-Format.md](Scenario-Format.md)).

## Threats

☐ Proposed 2026-12-10. An agent wrote the code under test, and its session can
write its own workspace. Each row names what that code or its session could do,
the requirement that stops it (or the open decision that will), and what is
observed when the requirement holds: the acceptance criterion of that
requirement.

| #      | Threat                                                                                                                                                             | Requirement                                                                                            | Observed when it holds                                                                                                                                                                                                                                                                                                                                                                                         |
| ------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------ | ------------------------------------------------------------------------------------------------------ | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| RTX-T1 | Test code reads a credential of the user, the session or the worker, such as a Windows worker's host key under Reprobuild's `trusted` profile                      | Obligation 1, [Backend profile](#backend-profile), [Lease profile](#lease-profile)                     | The probe of a profile reaches no key or credential, and a platform whose probe fails is not offered. With Reprobuild workers enrolled only under the `trusted` profile, `GET /api/v1/test-platforms` lists the Reprobuild backend for none of their platforms, and a run on one of them, `os.linux` included, that names `"backend": "reprobuild"` is refused with `409` naming the missing isolating profile |
| RTX-T2 | A session manufactures "passed, reused": it registers a key of its own in the store a verifier reads (the workspace's, by default) and signs a certificate with it | [Verification store](#verification-store): one named, pinned store outside every session's write reach | With a valid pinned store, a certificate signed by a key registered only in the session's workspace store is not reused: the test runs and reports `reused: false`                                                                                                                                                                                                                                             |
| RTX-T3 | Reuse goes ahead with no store, a missing store, or a store changed after it was pinned                                                                            | No store, no reuse ([Verification store](#verification-store))                                         | With no `certificate-store` configured, or a store whose digest does not match the pin, a `reuse: "certified"` run executes every test, reports `reused: false` and carries a `diagnostic` naming the cause                                                                                                                                                                                                    |
| RTX-T4 | A certificate is signed with a key the test code could read (RTX-T1), or vouches for a run that did not isolate, so it proves nothing                              | Signers no session can reach ([Verification store](#verification-store))                               | A certificate signed by the key of a worker enrolled under the `trusted` profile or by a requester's key, or one that states no isolating profile, is not reused                                                                                                                                                                                                                                               |
| RTX-T5 | A valid certificate of another test, platform or tree is offered for this one                                                                                      | Verified by Agent Harbor, before dispatch ([Verification store](#verification-store))                  | A certificate of the same test at another tree, or on another platform, is not reused: the test runs                                                                                                                                                                                                                                                                                                           |
| RTX-T6 | A submitter running in the session's sandbox rewrites the events it relays, so a test that failed on the worker is reported `passed`, with no trace in the tree    | Open: [decision D9](#open-decisions)                                                                   | Set when D9 is decided                                                                                                                                                                                                                                                                                                                                                                                         |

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
| Isolating Reprobuild lease profile                         | None: `hardened` is to provide it (Distributed-Execution M8); macOS and Windows need a VM   |
| Probe that shows a backend profile isolates                | Not found                                                                                   |
| Pinned verification store (`certificate-store`)            | Not found                                                                                   |

## Open Decisions

| #   | Question                                                 | Proposed answer                                                            |
| --- | -------------------------------------------------------- | -------------------------------------------------------------------------- |
| D1  | Where does backend selection live?                       | On the Agent Harbor server; front-ends see intents only                    |
| D2  | What must hold for a source on the AH executors backend? | Its commit is fetchable from a remote the executor can reach               |
| D3  | Do traces replay remotely by default?                    | Yes, through the runner's replay host; download on request                 |
| D4  | Does Agent Harbor own the test-run event schema?         | Yes, version 1 above; runners adapt to it                                  |
| D5  | Where are traces published?                              | Open: an Agent Harbor trace store, or a store the runner's extension names |
| D6  | May an operator allow a platform a non-isolating lease?  | No: the platform is refused until its backend profile isolates             |
| D7  | Who owns the verification store and its pin?             | The operator, on the server's host; a key change updates the pin           |
| D8  | Do macOS and Windows runs wait for an isolating profile? | Yes: refused until a profile there passes the probe (RTX-AREQ2, AREQ3)     |
| D9  | Where does the Reprobuild submitter run?                 | Outside every session's sandbox, fetching the commit as in D2 (RTX-T6)     |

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
