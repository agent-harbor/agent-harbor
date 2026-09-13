# ah-rest-server

Agent Harbor REST API server implementation.

## Architecture

### Design rationale: shared REST layer with swappable backends

The crate produces two binaries — a **production server** (`main.rs`) and a
**mock server** (`bin/mock_server.rs`) — but they are _not_ independent
implementations. Both share the exact same Axum router, route table, handler
functions, and middleware stack. The only things that differ are the backing
implementations of two trait objects injected into a shared `AppState`.

This is intentional. By routing every HTTP request through a single code path
regardless of the deployment mode, we guarantee that:

1. The REST surface (routes, serialization, status codes, error shapes,
   middleware behaviour) is identical in development, testing, and production.
   A bug found against the mock server is a bug in the real server, and vice
   versa.
2. The WebUI and any other REST client can be developed and tested against the
   mock server with confidence that the integration will behave the same way
   in production.
3. New endpoints or changes to existing ones are wired once, in
   `Server::build_app()`, and automatically apply to every deployment mode.

### How it works

```
                   ah-rest-api-contract
          (shared request/response types, validation)
                          │
                   ah-rest-server crate
                          │
           ┌──────────────┴───────────────┐
           │                              │
       main.rs                     bin/mock_server.rs
           │                              │
  DefaultServerDependencies    MockServerDependencies
  (DatabaseSessionStore,       (ScenarioSessionStore |
   TaskExecutor)                MockControlSessionStore,
           │                    MockTaskController)
           │                              │
           └───────► AppState ◄───────────┘
                        │
                  Server::with_state()
                        │
                  Server::build_app()   ← single route table
                        │
              shared handlers/*
```

Both entry points construct an `AppState` and hand it to `Server::with_state()`.
From that point on the code path is identical — `Server::build_app()` defines
every `/api/v1/*` route once, wires the shared middleware stack (CORS, tracing,
compression, rate limiting, request IDs), and returns the Axum `Router`.

### Dependency injection via trait objects

The swappable parts of the system are abstracted behind two traits held in
`AppState` (`state.rs`):

| Trait            | Purpose                                                                        | Production impl                          | Mock impl(s)                                                                                                                  |
| ---------------- | ------------------------------------------------------------------------------ | ---------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------- |
| `SessionStore`   | CRUD for sessions, events and logs; live event subscription                    | `DatabaseSessionStore` (SQLite)          | `ScenarioSessionStore` (in-memory, YAML playback), `MockControlSessionStore` (E2E control), `InMemorySessionStore` (dev/test) |
| `TaskController` | Lifecycle operations: stop, pause, resume, message injection, PTY subscription | `TaskExecutor` (real process management) | `MockTaskController` (no-ops)                                                                                                 |

The production binary (`main.rs`) wires these through
`DefaultServerDependencies`, while the mock binary uses
`MockServerDependencies` which accepts `ScenarioPlaybackOptions` for driving
pre-recorded session timelines from YAML scenario files.

A third dependency builder, `RealAgentDependencies`, exists for E2E tests that
need to spawn real ACP agents while still using the shared REST layer.

### AgentHarborFS AHR imports

The AgentHarborFS import routes support snapshot-carrying AHR files produced by
`ah agent record export --include-snapshot=slim|full`. `POST
/api/v1/agentharborfs/imports/ahr` accepts `application/vnd.ah.ahr`, extracts the
embedded `SNAPSHOT_MANIFEST`, verifies carried `SNAPSHOT_BLOB` records into the
receiver CAS, and returns a read-only AgentHarborFS mount path. Full-mode AHR files
carry every file and symlink blob referenced by the manifest, including
generated/default-excluded content, so imports work without access to the
source daemon. The AHR reader uses the embedded `SNAPSHOT_INDEX` for carried
blob lookup and reports index-use evidence in imported branch status.

### Shared API contract types

All request and response types (`CreateTaskRequest`, `Session`,
`SessionEvent`, `SessionStatus`, `FilterQuery`, `LogEntry`, etc.) live in the
separate `ah-rest-api-contract` crate. Both the server handlers and the
TypeScript/Rust REST clients depend on this crate, ensuring wire-format
compatibility across the entire stack.

### Mock-only additions

When the mock server is started, `AppState::mock_control_state` is set to
`Some(...)`, which causes `Server::build_app()` to merge additional
`/__mock__/*` control routes (defined in `mock_control.rs`). These routes allow
E2E tests to inject events, advance scenario timelines, and reset state. They
are never present in the production binary.

## Binaries

### Production server (`main.rs`)

```
cargo run -p ah-rest-server -- --bind 127.0.0.1:3001 --cors
```

Uses SQLite for session persistence and a real `TaskExecutor` for process
lifecycle management.

### Mock server (`bin/mock_server.rs`)

```
cargo run -p ah-rest-server --bin mock_server -- --bind 127.0.0.1:3001 --cors
```

Uses in-memory stores and optional YAML scenario files for driving pre-recorded
session timelines. Scenario files can be passed with `--scenario <PATH>` (
repeatable) and playback speed can be adjusted with `--scenario-speed <MULTIPLIER>`.

If no scenarios are specified, the server looks for a `tests/scenarios/webui`
directory in the current working directory, or the path in the
`AH_SCENARIO_DIR` environment variable.
