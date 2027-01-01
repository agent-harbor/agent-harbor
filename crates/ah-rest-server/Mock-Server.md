# Mock Server

The mock server (`bin/mock_server.rs`) provides a fully functional Agent Harbor
REST API backed by in-memory stores instead of a real database and process
manager. It is designed for WebUI development, E2E testing, and demo purposes.

See also [`README.md`](./README.md) for the shared architecture between the
production and mock binaries.

## Operating modes

The mock server operates in one of two mutually exclusive modes depending on
whether scenario files are supplied at startup.

### 1. Scenario playback

When scenario files are found, the server loads them and uses
`ScenarioSessionStore` to drive pre-recorded session timelines. They come from
the first of these that applies:

1. the `--scenario` paths;
2. `AH_SCENARIO_DIR`;
3. `tests/scenarios/webui` under the working directory, when it exists and
   `--no-default-scenarios` is not given.

**Scenario selection** uses Levenshtein distance matching
(`ScenarioMatcher::best_match`) between the `prompt` field of the incoming
`CreateTaskRequest` and each scenario's `initialPrompt` metadata, compared as
given, with no case, whitespace or Unicode normalization. The scenario with the
smallest edit distance is selected. Scenarios are considered in load order:
`--scenario` paths in the order given, and the files of a directory in byte
order of their names. A tie goes to the scenario loaded first, so the choice
does not depend on how the filesystem lists a directory. If no scenario has an
effective initial prompt, the first loaded scenario is used as a fallback.

This matching strategy is shared with `llm-api-proxy` and is implemented in the
`ah-scenario-format` crate (`src/matching.rs`).

**Playback lifecycle:**

1. The client creates a session via `POST /api/v1/sessions`.
2. The best-matching scenario is selected per the algorithm above.
3. A background Tokio task replays the scenario timeline, emitting
   `SessionEvent` values (status changes, tool use, logs, file edits, etc.)
   with the recorded inter-event timing scaled by `--scenario-speed`.
4. Playback records each event in the session before publishing it, and SSE
   subscribers (`GET /api/v1/sessions/:id/events/stream`) are served by the
   production handler: the recorded events after their cursor, then the live
   tail, with no gap at the handover
   ([REST-Service/API.md § Hot-path performance architecture](../../specs/REST-Service/API.md#hot-path-performance-architecture)).
   A client that subscribes after creating the session, even after the
   timeline has finished, receives every event.
5. After the timeline completes, the connection lingers for
   `--scenario-linger-secs` seconds (if set), then the session reaches its
   terminal status.

### 2. Programmatic control

When none of these supplies scenario files, the server uses `MockControlSessionStore`
and exposes the `/__mock__/*` control API for E2E tests to inject state and
verify behaviour programmatically.

## `/__mock__/*` control API

These routes are only present in the mock binary (never in production). They
are mounted when `AppState::mock_control_state` is `Some(...)`.

The mock server authenticates no caller, on these routes or any other:
`tenant_id` and `project_id` partition test fixtures, not identities, and
whoever reaches the port can read captured requests and change or reset any
fixture. So it serves loopback only and refuses to start with another
`--bind`, with `--named-api-keys-file` too: these routes ask for no key.

### `POST /__mock__/expect`

Register a request/response expectation. `method` is optional; when present,
only a request with that method matches, so one URL can answer `GET` and `POST`
differently. `owner` is optional and names the registering test context.

**Request body:**

```json
{
  "org_id": "t1",
  "project_id": "p1",
  "owner": "ctx-1",
  "method": "GET",
  "url_pattern": "/api/v1/sessions",
  "response": {
    "status": 200,
    "body": { "ok": true },
    "headers": {}
  }
}
```

**Response:**

```json
{ "expectation_id": "<uuid>", "status": "created" }
```

### `POST /__mock__/state`

Seed the mock store with sessions and/or draft tasks.

**Request body:**

```json
{
  "org_id": "t1",
  "project_id": "p1",
  "owner": "ctx-1",
  "sessions": [
    /* Session objects */
  ],
  "drafts": [
    /* DraftTask objects */
  ]
}
```

**Response:**

```json
{ "sessions_created": 2, "drafts_created": 1 }
```

### `DELETE /__mock__/reset`

Clear all mock state for a tenant (or tenant+project). With `owner`, clear only
that context's fixtures; the tenant is dropped when its last owner leaves.

**Query parameters:** `?org_id=t1&project_id=p1&owner=ctx-1`

**Response:**

```json
{
  "expectations_removed": 1,
  "sessions_removed": 2,
  "drafts_removed": 1,
  "tenant_removed": false,
  "owners_remaining": 1
}
```

### `GET /__mock__/requests`

Retrieve captured requests, optionally filtered by URL pattern and/or method.

**Query parameters:** `?org_id=t1&project_id=p1&url_pattern=/sessions&method=POST`

**Response:**

```json
{
  "requests": [
    {
      "method": "POST",
      "url": "/api/v1/sessions",
      "headers": {},
      "body": "...",
      "timestamp": "2025-01-01T00:00:00Z"
    }
  ]
}
```

## CLI flags

| Flag                            | Default           | Description                                                                                  |
| ------------------------------- | ----------------- | -------------------------------------------------------------------------------------------- |
| `--bind <ADDR>`                 | `127.0.0.1:38180` | Bind address, loopback only                                                                  |
| `--cors`                        | off               | Enable CORS headers                                                                          |
| `--log-level <LEVEL>`           | `info`            | Log level (`trace`, `debug`, `info`, `warn`, `error`)                                        |
| `--scenario <PATH>`             | _(none)_          | Scenario file or directory (repeatable)                                                      |
| `--scenario-speed <MULTIPLIER>` | `1.0`             | Playback speed multiplier (e.g. `0.2` = 5x faster)                                           |
| `--scenario-linger-secs <SECS>` | _(none)_          | Keep connections open after timeline finishes                                                |
| `--scenario-define KEY=VAL`     | _(none)_          | Symbol for scenario rule evaluation (repeatable)                                             |
| `--no-default-scenarios`        | off               | Do not discover `tests/scenarios/webui`; a harness that needs programmatic control passes it |

## Environment variables

| Variable              | Description                                                                                           |
| --------------------- | ----------------------------------------------------------------------------------------------------- |
| `AH_SCENARIO_DIR`     | Default scenario directory when no `--scenario` flags are given                                       |
| `AH_SCENARIO_DEFINES` | Fallback symbol table for scenario rule evaluation (used when no `--scenario-define` flags are given) |

## Known limitations

- **`/__mock__/state` sessions are disconnected from `ScenarioSessionStore`.**
  Sessions injected via the `/__mock__/state` endpoint live in
  `MockControlSessionStore`'s in-memory map, while scenario-driven sessions
  live in `ScenarioSessionStore`'s separate map. The two stores are mutually
  exclusive — the server uses one or the other based on whether scenario files
  were supplied. Mixing programmatic state injection with scenario playback in
  a single server instance is not supported.
