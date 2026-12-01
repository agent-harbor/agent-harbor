# How to Solve Test Concurrency Issues

When tests spawn daemons or shared infrastructure, running them in parallel can
expose two different classes of concurrency problems. Treat them differently:

1. **Per-test resource collisions.** Some tests genuinely need isolated
   instances of a component, but those instances accidentally fight over ports,
   Unix-domain socket paths, log paths, temporary directories, config files, or
   similar per-test resources. Fix these tests by using dynamic resource
   allocation. Dynamic port allocation is the common example, but the same
   pattern applies to socket paths, log files, and directories: allocate a
   unique resource for the test, have the component announce or return the
   actual resource, and have the harness consume that value.
2. **Shared component load failures.** Some tests intentionally exercise the
   same shared component concurrently, such as an FS snapshots daemon. If that
   shared component flakes, crashes, leaks resources, or corrupts state under
   concurrent users, treat that as a bug in the component or its test harness.
   Do not hide it with serialization unless you have a documented short-term
   quarantine while the underlying bug is being fixed.

The concrete examples below focus on TCP ports because they are the most common
collision, but the policy is broader: prefer per-test isolation for per-test
resources, and fix shared components that fail under load.

## Shared components that must handle concurrency

Some components are shared services or host integrations by design. Tests that
stress them with concurrent clients are valuable because they model real use.
Failures under concurrent test load should normally be fixed in the component,
not avoided by serializing the tests.

Known examples:

- FS snapshots daemon.
- FUSE and WinFSP hosts.
- AgentHarborFS interpose daemon.

Keep this list current as new shared components are added. If a test exposes a
concurrency failure in one of these components, either fix the component in the
same change or document a short-term quarantine with a clear follow-up issue.

## The problem

nextest runs test binaries in parallel. If two tests hard-code the same port
(or even use the `allocate_port()` helper), they can race:

1. Test A allocates port 9123 (bind → read port → **drop listener**).
2. Before Test A's daemon binds 9123, Test B grabs it.
3. Test A's daemon fails with `EADDRINUSE`.

This is a classic **TOCTOU (Time-Of-Check-Time-Of-Use)** race. The ACP scenario
harness therefore removed its former `allocate_port()` helper; do not
reintroduce a bind/read/drop allocator in front of a separately spawned child.
Other test harnesses that still expose such helpers must not use their returned
ports for delayed process startup.

## The solution: dynamic resource allocation

For per-test resource collisions, make each test instance use resources that
cannot collide with other concurrently running tests. For files and directories,
prefer `tempfile` or a test-specific path that includes a unique ID. For Unix
sockets, create the socket under a unique temporary directory. For logs, write to
a unique per-test log file. For ports, use the stdout-announcement pattern below.

### Dynamic port allocation via stdout announcement

Instead of pre-allocating a port and hoping it stays free, let the daemon
itself bind to port 0 (OS picks an ephemeral port) and **announce** the
assigned port on stdout. The test harness reads stdout and discovers the
actual port.

#### Daemon side

Every daemon that supports dynamic port allocation must:

1. Accept port 0 as a valid input.
2. Bind to `127.0.0.1:0` — the OS assigns an available ephemeral port.
3. Read back the actual port from the bound socket.
4. Print a **port announcement line** to stdout in a well-known format.

Example from `llm-api-proxy` (`crates/llm-api-proxy/src/main.rs`):

```rust
let addr = SocketAddr::from(([127, 0, 0, 1], port));
let listener = tokio::net::TcpListener::bind(addr).await?;
let actual_port = listener.local_addr()?.port();

// Machine-parseable announcement on stdout
#[allow(clippy::disallowed_methods)]
{
    println!("[llm-api-proxy] Server listening on port {}", actual_port);
}
```

The announcement prefix is a crate-level constant so tests can import it:

```rust
pub const PORT_ANNOUNCEMENT_PREFIX: &str =
    "[llm-api-proxy] Server listening on port ";
```

Both `llm-api-proxy` and `ah-rest-server` follow this convention. When adding
a new daemon, define your own `PORT_ANNOUNCEMENT_PREFIX` constant and print
it to stdout after binding.

#### Test side

The test spawns the daemon with port 0, captures stdout, and scans for the
announcement:

```rust
// Spawn proxy with dynamic port — no pre-allocation needed
let proxy = orchestrator.spawn_proxy_dynamic(&scenario_file).await?;
let port = proxy.port(); // discovered from stdout
```

The handle that spawns the daemon owns it for its whole life:

- It sets `kill_on_drop(true)` on the command before spawning, so a handle that is dropped, or a
  test that panics, never leaves the daemon running.
- It reads stdout from the moment the pipe is captured and **keeps draining it** after the
  announcement. Dropping the reader closes the pipe, and a daemon that keeps logging then fails
  with `EPIPE`.
- It tells readiness (the `PORT_ANNOUNCEMENT_PREFIX` line), early exit (stdout closed before the
  announcement) and timeout apart, and on early exit or timeout it kills and reaps the child
  before returning the error.

`ProxyHandle::spawn_with_log_timeout` and `drain_stdout_and_discover` in
`tests/e2e-tests/acp-client-runs-scenario/src/proxy_handle.rs` are the reference implementation.

## When to use nextest serialization instead

Dynamic resource allocation is the **first choice** for per-test resource
collisions. Reserve nextest test-group serialization (`max-threads = 1` in
`.config/nextest.toml`) for cases where:

- Tests contend on host-global resources that cannot reasonably be isolated
  per test, such as KVM devices, scarce PTY devices, or Cargo build locks.
- The daemon doesn't support port 0 and can't be modified (third-party binary).
- Tests share **global mutable state** like a singleton config file or database.

Do not serialize tests just because they put load on a shared component. If a
shared component is expected to serve concurrent users in production, concurrency
failures in tests should drive a component fix: add locking, eliminate global
state, isolate request state, improve cleanup, make resource ownership explicit,
or add focused stress/regression coverage for the bug.

See `.config/nextest.toml` for existing test-group definitions and the comments
explaining why each group exists.

## Checklist for fixing a port-contention test failure

1. Confirm the failure is `EADDRINUSE` or a connection-refused race (check
   nextest output / CI logs).
2. Verify the daemon supports port 0. If not, add support following the
   pattern above.
3. Update the test to pass port 0 and read the actual port from the handle.
4. Remove any `allocate_port()` calls — they are the TOCTOU anti-pattern.
5. If the test was added to a nextest serialization group solely for port
   contention, remove it from that group.
6. Run the test under full workspace load (`just test-rust`) to verify it no
   longer flakes.
