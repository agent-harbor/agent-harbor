# ah-command-trace-server

A Tokio-based server library for the Agent Harbor command tracing subsystem. This crate provides the server-side infrastructure for receiving and processing command trace events from injected shims running in traced processes.

## Overview

The command-execution tracing subsystem provides end-to-end visibility into every process launched within an Agent Harbor session. This crate implements the recorder service that:

- Accepts Unix domain socket connections from command trace shims
- Handles the SSZ-based protocol handshake
- Receives `CommandStart` and `CommandChunk` events from traced processes
- Provides a simple, high-level API for building custom recorders

The server is designed to be embedded in higher-level components (such as `ah-recorder`) that need to capture subprocess activity.

## Architecture

```
                    ┌─────────────────────┐
                    │   ah-recorder       │
                    │   (or other host)   │
                    └──────────┬──────────┘
                               │ uses
                               ▼
┌─────────────────────────────────────────────────────────┐
│              ah-command-trace-server                     │
│  ┌──────────────────┐    ┌───────────────────────────┐  │
│  │ CommandTraceServer│    │      test_utils           │  │
│  │                  │    │  ┌─────────────┐          │  │
│  │ - Unix socket    │    │  │ TestServer  │          │  │
│  │ - SSZ decode     │    │  │ - collect   │          │  │
│  │ - Handler loop   │    │  │   requests  │          │  │
│  └────────┬─────────┘    │  │ - auto-ack  │          │  │
│           │              │  └─────────────┘          │  │
└───────────┼──────────────┴───────────────────────────┘  │
            │                                              │
            │ Unix socket (length-prefixed SSZ)            │
            ▼                                              │
┌─────────────────────────────────────────────────────────┐
│           ah-command-trace-shim                          │
│  (LD_PRELOAD/DYLD_INSERT_LIBRARIES)                      │
│  - Self-reports process metadata                         │
│  - Captures stdout/stderr writes                         │
│  - Streams CommandChunk events                           │
└─────────────────────────────────────────────────────────┘
```

### Related Crates

| Crate                                                         | Description                                                                              |
| ------------------------------------------------------------- | ---------------------------------------------------------------------------------------- |
| [`ah-command-trace-proto`](../ah-command-trace-proto)         | SSZ protocol message types (`Request`, `Response`, `CommandStart`, `CommandChunk`, etc.) |
| [`ah-command-trace-shim`](../ah-command-trace-shim)           | The preload shim library injected into traced processes                                  |
| [`ah-command-trace-client`](../ah-command-trace-client)       | Client library used by the shim to connect to the server                                 |
| [`ah-command-trace-e2e-tests`](../ah-command-trace-e2e-tests) | End-to-end integration tests for the tracing subsystem                                   |

## Key Types

### `CommandTraceServer`

The main server type that listens on a Unix domain socket and dispatches incoming requests to a user-provided handler function.

```rust
use ah_command_trace_server::CommandTraceServer;
use ah_command_trace_proto::{Request, Response, HandshakeResponse};
use tokio::sync::oneshot;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let socket_path = "/tmp/trace.sock";
    let mut server = CommandTraceServer::new(socket_path);

    // Create shutdown channel
    let (shutdown_tx, shutdown_rx) = oneshot::channel();

    // Define request handler
    let handler = |request: Request| async move {
        match request {
            Request::Handshake(msg) => {
                println!("Handshake from PID {}", msg.pid);
                Some(Response::Handshake(HandshakeResponse {
                    success: true,
                    error_message: None,
                }))
            }
            Request::CommandStart(cmd) => {
                println!("Command started: {:?}", String::from_utf8_lossy(&cmd.executable));
                None // One-way message, no response
            }
            Request::CommandChunk(chunk) => {
                println!("Output chunk: {} bytes", chunk.data.len());
                None // One-way message, no response
            }
        }
    };

    server.run(handler, shutdown_rx).await?;
    Ok(())
}
```

### `test_utils::TestServer`

A convenience wrapper for testing that automatically collects all received requests and responds appropriately to handshakes.

```rust
use ah_command_trace_server::test_utils::TestServer;
use tempfile::TempDir;

#[tokio::test]
async fn test_shim_integration() {
    let temp_dir = TempDir::new().unwrap();
    let socket_path = temp_dir.path().join("test.sock");

    let server = TestServer::new(&socket_path);

    // Run server with timeout (automatically handles shutdown)
    let server_future = server.run();

    // ... spawn traced process pointing at socket_path ...

    // After test completes, inspect collected requests
    let requests = server.get_requests().await;
    assert!(!requests.is_empty());
}
```

### `ServerError`

Error type for server operations:

- `ServerError::Io` - I/O errors (socket binding, read/write failures)
- `ServerError::SszDecode` - SSZ protocol decoding errors
- `ServerError::Shutdown` - Server shutdown was requested
- `ServerError::FrameTooLarge` - a client declared a frame longer than any client sends; its connection is closed unread
- `ServerError::FrameTimeout` - a started frame did not finish within `ServerLimits::frame_read_timeout`; its connection is closed

## Protocol

The server uses a length-prefixed SSZ binary protocol:

1. **Message framing**: Each message is prefixed with a 4-byte little-endian length
2. **Serialization**: Message payloads use SSZ (Simple Serialize) encoding
3. **Request types**:
   - `Handshake` - Initial connection handshake (requires response)
   - `CommandStart` - Process execution started (one-way)
   - `CommandChunk` - stdout/stderr output captured (one-way)
   - `CommandEnd`, `FileWrite` - process ended, file written (one-way)
   - `ExecCheck` - exec-time veto for a destructive-class command (requires response)
   - `AllowlistInsert`, `AllowlistMatchConsume` - server-owned allowlist ops (require responses)

See [`ah-command-trace-proto`](../ah-command-trace-proto) for complete message definitions.

### Limits

The length prefix is the client's to declare, so the server judges it before it reads or allocates any of the body (`ServerLimits`, defaults on the constants in `src/lib.rs`, SEC-640):

| Limit                       | Default                 | What happens past it                                                                                                                                                                                                                                                                                                                                     |
| --------------------------- | ----------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `MAX_FRAME_BYTES`           | 16 MiB                  | The frame is read through a fixed buffer and dropped; the connection stays in step. A length beyond any single `write(2)` closes the connection unread.                                                                                                                                                                                                  |
| `MAX_EXEC_FRAME_BYTES`      | 8 MiB                   | For a `CommandStart` or `ExecCheck`, told by the body's first byte: dropped like a frame over `MAX_FRAME_BYTES`. The longest exec Linux runs encodes to under 6 MiB (measured: 5.875 MiB).                                                                                                                                                               |
| `MAX_BUFFERED_FRAME_BYTES`  | 64 MiB                  | Per session, for frames over one 64 KiB read and for decoded requests over 64 KiB (`decoded_request_bytes`, which can be several times the frame): a frame the budget cannot hold is dropped; a request is priced from its SSZ offsets and its price drawn before it is decoded, and one the budget cannot cover is answered busy without being decoded. |
| `MAX_CONNECTIONS`           | 1024                    | Per session (one server per session socket), and at most the session's share of the process pool: the connection's first request is answered no, with a reason starting `trace server busy`, then closed.                                                                                                                                                |
| `ConnectionPool::process()` | half of `RLIMIT_NOFILE` | Every server in the process draws from one pool, sized from the open-file limit after raising it soft to hard; a session's share is a quarter of it. At the pool's capacity an exec check sent without a handshake is still judged; one sent after a handshake (the shim's veto, the recorder's gate) is refused busy.                                   |
| `FRAME_READ_TIMEOUT`        | 30 s                    | From a frame's first byte to its last; the connection is closed.                                                                                                                                                                                                                                                                                         |
| `IDLE_TIMEOUT`              | 10 min                  | Closed only when its own session was refused a connection over its share in the last 2 s (one per refusal); never merely for being idle, since the shim does not survive a closed connection.                                                                                                                                                            |

Bodies are read in reads of at most 64 KiB into a buffer that grows with what arrives, never one allocation of the declared length.

An `accept` that fails for want of descriptors, socket buffers or memory, because its connection went away first, or because a signal interrupted it, is tried again after 5 ms, then twice as long after each further failure, up to 1 s; the failures are logged at most once per 10 s. Any other failure, first of all one that says the listener itself is unusable (its descriptor closed, or not a listening stream socket), stops the server with `ServerError::ListenerFailed`, which names the socket: the session's connections close, and its exec checks fail closed.

## Configuration

The server is configured primarily through the socket path provided at construction time. The shim connects using environment variables:

| Environment Variable   | Description                                    |
| ---------------------- | ---------------------------------------------- |
| `AH_CMDTRACE_SOCKET`   | Path to the Unix domain socket                 |
| `AH_CMDTRACE_DISABLED` | Set to `1` to disable shim connection attempts |
| `AH_CMDTRACE_LOG`      | Enable shim-side logging for debugging         |

## Usage in Tests

The `TestServer` is designed for integration testing:

```rust
use ah_command_trace_server::test_utils::TestServer;
use ah_command_trace_proto::Request;
use tempfile::TempDir;

#[tokio::test]
async fn verify_output_capture() {
    let temp_dir = TempDir::new().unwrap();
    let socket_path = temp_dir.path().join("trace.sock");
    let server = TestServer::new(&socket_path);

    let server_future = server.run();
    let test_future = async {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        // Execute traced process here...
    };

    let result = tokio::time::timeout(
        std::time::Duration::from_secs(30),
        async { tokio::join!(server_future, test_future) }
    ).await;

    // Inspect captured events
    let requests = server.get_requests().await;
    let chunks: Vec<_> = requests.iter()
        .filter_map(|r| match r {
            Request::CommandChunk(c) => Some(c),
            _ => None,
        })
        .collect();

    assert!(!chunks.is_empty(), "Expected output chunks");
}
```

## Design Decisions

### Self-Reporting Shim Initialization

The shim self-reports immediately after connecting, gathering PID, PPID, argv, environment, cwd, and executable path from the already-exec'd process image. This eliminates the need for instrumenting `exec*`/`clone`/`vfork`, keeping the code async-signal-safe.

### Fail-Open Connection Strategy

The shim lazily connects and attempts a single handshake. If it fails, the shim downgrades to a no-op state, ensuring the developer's workload continues even if the recorder socket is unavailable.

### Graceful Shutdown

The server supports graceful shutdown via a `oneshot::Receiver<()>`. When the shutdown signal is received (or the sender is dropped), the server completes the current accept loop iteration and exits cleanly.

## References

- [Command Execution Tracing Design Rationale](../../specs/Command-Execution-Tracing.md) - Design spec with detailed rationale
- [Repository Layout](../../specs/Repository-Layout.md) - Crate organization and relationships
