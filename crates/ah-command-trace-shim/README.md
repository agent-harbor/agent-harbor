# ah-command-trace-shim

<!-- cspell:words connectx -->

Cross-platform interposition shim for capturing command execution and output streams.

## Features

- Loads via `DYLD_INSERT_LIBRARIES` (macOS) or `LD_PRELOAD` (Linux).
- Performs a handshake with the recorder over a Unix socket using SSZ-compatible messages.
- Captures process execution and output streams.

## Artifact naming

The crate is `crate-type = ["cdylib"]`, so Cargo's per-platform naming applies:

| Platform | `target/<profile>/` artifact                  |
| -------- | --------------------------------------------- |
| Linux    | `libah_command_trace_shim.so`                 |
| macOS    | `libah_command_trace_shim.dylib`              |
| Windows  | `ah_command_trace_shim.dll` (no `lib` prefix) |

Copies under `target/<profile>/deps/` may carry a `-<metadata-hash>` stem suffix.
**Do not hand-roll this match.** Every consumer must use
[`ah_command_trace_proto::shim_artifact`], which owns the predicate and the
directory scan. Hand-rolled `libah_command_trace_shim*.{so,dylib}` tests are what
made the shim undiscoverable on Windows, and a naive `ah_command_trace_shim*`
prefix test wrongly matches the unrelated `ah_command_trace_shim_static.dll`
(the SBI-M1 static-injection shim) that lands in the same directory.

## Platform support matrix

The three platform backends do NOT currently offer the same capabilities:

| Capability                                                 | Linux        | macOS                   | Windows                                                            |
| ---------------------------------------------------------- | ------------ | ----------------------- | ------------------------------------------------------------------ |
| Builds / ships a loadable artifact                         | yes          | yes                     | **yes** (`src/platform/windows.rs`, Detours via `stackable-hooks`) |
| Command trace hooks (exec/stdout/stderr)                   | yes          | yes                     | yes, _if the DLL gets loaded_                                      |
| Loaded into the agent by the launcher                      | `LD_PRELOAD` | `DYLD_INSERT_LIBRARIES` | **no** — see below                                                 |
| `connect(2)` redirection (`AH_CMDTRACE_CONNECT_REDIRECTS`) | yes          | yes                     | **no** — see below                                                 |

Two distinct Windows gaps, both real and both open:

1. **No bootstrap injection.** Windows has no environment-variable preload.
   Detours injects at process creation via `DetourCreateProcessWithDllsW`, but
   `llm-api-proxy`'s `inject_command_trace_shim` spawns through
   `tokio::process::Command`, so the DLL is never loaded into the agent. The shim
   _does_ implement `DetourCreateProcessWithDllsW` itself, but only to propagate
   into grandchildren once it is already resident.
2. **No connect-redirect backend.** `net_redirect` and `posix` are
   `#[cfg(any(target_os = "macos", target_os = "linux"))]` in `src/lib.rs`, and
   `platform/windows.rs::initialize_shim` explicitly leaves the
   `connect_redirect_hooks` branch unimplemented. Winsock `connect`/`WSAConnect`
   hooks would have to be added there.

Consequence for LLM request capture on Windows: agents whose own transport is
redirected by ENVIRONMENT are captured today (Claude via `ANTHROPIC_BASE_URL`,
Codex/Grok via `HTTPS_PROXY` + `OPENAI_BASE_URL`, AntiGravity via `HTTPS_PROXY`,
and the Node clients via the `NODE_OPTIONS` connect shim). Agents that would rely
on the native `connect(2)` hook alone are not redirected there until gap 2 is
closed.

## Environment Variables

| Variable                                   | Description                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                  | Default   |
| ------------------------------------------ | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------- |
| `AH_CMDTRACE_SOCKET`                       | Path to the recorder's Unix-domain socket. When unset, tracing self-disables (connect redirection still works if configured).                                                                                                                                                                                                                                                                                                                                                                                                                                                                | _(unset)_ |
| `AH_CMDTRACE_LOG`                          | Set to `1`/`true`/`yes`/`on` to write shim diagnostics to the stderr of each process the shim is loaded into. Unset or any other value keeps the shim silent: that stream belongs to the traced process (an agent's output).                                                                                                                                                                                                                                                                                                                                                                 | _(unset)_ |
| `AH_CMDTRACE_CONNECT_REDIRECTS`            | Optional comma-separated TCP connect redirect rules. Syntax: `DEST_HOST:DEST_PORT=REDIRECT_HOST:REDIRECT_PORT`. Hosts must be literal IP addresses, except `localhost` maps to `127.0.0.1`. Example: `93.184.216.34:443=127.0.0.1:18080`.                                                                                                                                                                                                                                                                                                                                                    | _(unset)_ |
| `AH_CMDTRACE_CONNECT_REDIRECT_HOSTS`       | Optional comma-separated host rules. Syntax: `HOST:PORT=REDIRECT_HOST:REDIRECT_PORT`, with `HOST` a DNS name (case-insensitive, trailing dot ignored) and a literal redirect target. The shim interposes `getaddrinfo(3)` and records every address (IPv4 and IPv6) the process resolves `HOST` to; a TCP connect to a recorded address on `PORT` is redirected like a literal match, whichever address the provider's DNS handed out. A client that resolves without `getaddrinfo(3)` is not covered. One malformed rule disables them all. Example: `api.example.com:443=127.0.0.1:18080`. | _(unset)_ |
| `AH_CMDTRACE_CONNECT_REDIRECT_FAIL_CLOSED` | Set to `1`/`true`/`yes`/`on` to refuse (`ECONNREFUSED`) every TCP connect to a destination outside the host (not loopback, not the unspecified address) that matches no redirect rule, with or without rules configured. Only `connect()`/`connectx()` are hooked: UDP, Linux TCP Fast Open `sendto()` and direct syscalls are not covered. For hermetic runs; production leaves it unset.                                                                                                                                                                                                   | _(unset)_ |

Malformed connect redirect configuration fails open: no redirection is applied
and normal `connect()` behavior is preserved, unless fail-closed mode is on, in
which case every non-local connect is refused. On macOS `connectx()` takes the
same decisions as `connect()`.

## Development

Build the shim library:

```bash
cargo build -p ah-command-trace-shim
```

Run the smoke tests:

```bash
cargo test -p ah-command-trace-shim --test shim_injection_smoke
```

## Architecture

The shim uses a layered architecture:

- `src/lib.rs`: Cross-platform core logic and shared types
- `src/platform/macos.rs`: macOS-specific DYLD interposition
- `src/platform/linux.rs`: Linux-specific LD_PRELOAD interposition
- `src/platform/windows.rs`: Windows Detours interposition via `stackable-hooks`
  (compiled unconditionally on Windows targets — no feature flag). See the
  platform support matrix above for what it does and does not implement.
- `src/unsupported.rs`: Stub implementation for unsupported platforms

The end-to-end tests are in a separate crate (`ah-command-trace-e2e-tests`) to avoid recursive injection during testing.
