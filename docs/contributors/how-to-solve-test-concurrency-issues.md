# How to Solve Test Concurrency Issues

When tests spawn daemons that bind to TCP ports, running them in parallel can
cause port collisions. This guide documents the preferred solution.

## The problem

nextest runs test binaries in parallel. If two tests hard-code the same port
(or even use the `allocate_port()` helper), they can race:

1. Test A allocates port 9123 (bind → read port → **drop listener**).
2. Before Test A's daemon binds 9123, Test B grabs it.
3. Test A's daemon fails with `EADDRINUSE`.

This is a classic **TOCTOU (Time-Of-Check-Time-Of-Use)** race. The
`allocate_port()` function in `port_allocator.rs` documents this caveat
explicitly.

## The solution: dynamic port allocation via stdout announcement

Instead of pre-allocating a port and hoping it stays free, let the daemon
itself bind to port 0 (OS picks an ephemeral port) and **announce** the
assigned port on stdout. The test harness reads stdout and discovers the
actual port.

### Daemon side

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

### Test side

The test spawns the daemon with port 0, captures stdout, and scans for the
announcement:

```rust
// Spawn proxy with dynamic port — no pre-allocation needed
let proxy = orchestrator.spawn_proxy_dynamic(&scenario_file).await?;
let port = proxy.port(); // discovered from stdout
```

Under the hood, `ProxyHandle::spawn()` calls `discover_port()` which reads
stdout lines and matches against `PORT_ANNOUNCEMENT_PREFIX`:

```rust
async fn discover_port(stdout: ChildStdout) -> Result<u16> {
    let mut reader = BufReader::new(stdout).lines();
    while let Some(line) = reader.next_line().await? {
        if let Some(port_str) = line.strip_prefix(PORT_ANNOUNCEMENT_PREFIX) {
            return Ok(port_str.trim().parse()?);
        }
    }
    bail!("Daemon exited without printing port announcement");
}
```

A timeout wraps the discovery to avoid hanging indefinitely if the daemon
crashes before printing:

```rust
let port = timeout(Duration::from_secs(10), discover_port(stdout))
    .await
    .context("Timeout waiting for port announcement")??;
```

## When to use nextest serialization instead

Dynamic port allocation is the **first choice** for port contention. Reserve
nextest test-group serialization (`max-threads = 1` in `.config/nextest.toml`)
for cases where:

- Tests contend on **non-port resources** (UDS sockets, file locks, KVM
  devices, Cargo build locks).
- The daemon doesn't support port 0 and can't be modified (third-party binary).
- Tests share **global mutable state** like a singleton config file or database.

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
