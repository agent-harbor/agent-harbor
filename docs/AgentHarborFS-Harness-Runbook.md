# AgentHarborFS Harness Runbook

This runbook documents the supported workflows for exercising the AgentHarborFS
provider through the external test harness that backs the First Release **R4 –
AgentHarborFS integration** milestone. Follow these steps when validating changes
locally or when reproducing CI runs that cover the provider matrix.

## 1. Prerequisites

- Enter the repo root and allow the Nix shell to activate (`direnv allow`).
- Select this checkout's test snapshots daemon in the shell you run the
  harness from: `export AH_DEV_MODE=1`. The dev shell does not set it, because
  the per-worktree daemon `just start-ah-fs-snapshots-daemon` starts is a test
  daemon (it serves only the ZFS test pool) and every `ah` started there that
  is not a test must reach the production daemon. Test entry points select it
  themselves (`just test-*`, `cargo nextest run`, the `scripts/test-*`
  harnesses); a command you type by hand, like the `ah-fs-snapshots-daemonctl`
  calls below, needs it in its environment
  (`specs/FS-Snapshots/FS-Snapshots-Overview.md` § "Development Mode").
  Unset it (`unset AH_DEV_MODE`) when you are done, or use a separate shell:
  any other `ah` started from that shell would reach the test daemon too.
- Ensure the AgentHarborFS daemon and interpose shim build cleanly:

  ```bash
  just build-rust-test-binaries
  ```

  The command builds the `fs-snapshots-harness-driver` binary together with the
  AgentHarborFS daemon, shim, and supporting crates.

## 2. Building the harness driver explicitly

When iterating on the harness itself you can rebuild just the driver:

```bash
cargo build -p fs-snapshots-test-harness \
    --bin fs-snapshots-harness-driver \
    --no-default-features \
    --features git,zfs,btrfs,agentharborfs
```

The binary is written to `target/debug/fs-snapshots-harness-driver` (or under `$CARGO_TARGET_DIR` if set).

## 3. Running the provider matrix via `cargo test`

The R4 verification matrix is wired into the `ah-fs-snapshots` crate. Run the
suite from the repo root:

```bash
cargo test -p ah-fs-snapshots --test integration -- \
  test_git_provider_matrix \
  test_zfs_provider_matrix \
  test_btrfs_provider_matrix \
  test_agentharborfs_provider_matrix
```

Each test shell-outs to the harness driver and streams results through the
structured logger. Per-test output is captured under
`target/tests/ah-fs-snapshots/*`.

## 4. Running the harness driver directly

When debugging a single provider it is often faster to invoke the driver
manually:

```bash
"${CARGO_TARGET_DIR:-target}"/debug/fs-snapshots-harness-driver provider-matrix --provider git
```

Replace `git` with `zfs`, `btrfs`, or `agentharborfs` as needed. The driver emits a
single-line status report to stdout while detailed traces go to
`target/tests/fs-snapshots-test-harness/*`.

## 5. AgentHarborFS-specific setup (macOS)

The AgentHarborFS provider requires the interpose shim to be preloaded so file system
calls are routed through `agentharborfs-daemon`. The daemon supervisor now exposes a
`mount_agentharborfs_interpose` RPC, so the macOS workflow is:

```bash
just start-ah-fs-snapshots-daemon

# Launch (or reconfigure) the interpose daemon via the supervisor and pin a
# per-run socket/runtime directory so every workspace/matrix shard is isolated
SOCKET_DIR="$(mktemp -d /tmp/agentharborfs-interpose.XXXXXX)"
SOCKET_PATH="$SOCKET_DIR/agentharborfs.sock"
"${CARGO_TARGET_DIR:-target}"/debug/ah-fs-snapshots-daemonctl \
  interpose mount \
  --repo-root "$(pwd)/tests/fixtures/repos/provider-agentharborfs" \
  --socket-path "$SOCKET_PATH" \
  --runtime-dir "$SOCKET_DIR" \
  --json

# Export the shim variables using the reported socket path (which should match
# the hint passed above)
export AGENTHARBORFS_INTERPOSE_SOCKET="$SOCKET_PATH"
export AH_ENABLE_AGENTHARBORFS_PROVIDER=1
export DYLD_INSERT_LIBRARIES="$(pwd)/${CARGO_TARGET_DIR:-target}/debug/libagentharborfs_interpose_shim.dylib"

"${CARGO_TARGET_DIR:-target}"/debug/fs-snapshots-harness-driver provider-matrix --provider agentharborfs
```

Use `ah-fs-snapshots-daemonctl interpose status --json` to verify PID/socket
details (the CLI prints the same schema consumed by `scripts/check-ah-fs-snapshots-daemon.sh`).

## 6. Log locations and cleanup

- Harness driver logs: `target/tests/fs-snapshots-test-harness/*`
- Provider matrix logs (from `ah-fs-snapshots` tests):
  `target/tests/ah-fs-snapshots/*`
- AgentHarborFS daemon logs honour the `ah-logging` configuration. Set
  `RUST_LOG=agentharborfs-daemon=debug` to increase verbosity when required.

Temporary sockets and mount points are cleaned automatically; if a run is
interrupted, remove the leftover paths under `/tmp` or the macOS `~/Library/Caches/ah`
tree.

## 7. Troubleshooting tips

- Use `FS_SNAPSHOTS_HARNESS_DEBUG=1` to keep the driver verbose without
  increasing global log levels.
- The harness will refuse to run if the driver binary is missing—rerun
  `just build-rust-test-binaries` to resolve.
- When AgentHarborFS requests fail, consult the daemon log for structured warnings and
  errors (all emitted via `tracing`). The harness propagates the error string
  back to the test output for quick scanning.
- Dogfooding a locally-rebuilt FUSE host through a **detached** managed session
  (`ah claude --detach --fs-snapshots agentharborfs --working-copy cow-overlay`)
  does not reach a custom `ah-fs-snapshots` daemon, even with
  `AH_FS_SNAPSHOTS_DAEMON_SOCKET` exported in the launching shell. The on-demand
  overlay provider (`ensure_fuse_host_for_workspace`) builds its client with
  `DaemonClient::new()`, which _does_ honour `AH_FS_SNAPSHOTS_DAEMON_SOCKET`, but
  the detached launch scrubs its environment before the run
  (`crates/ah-cli/src/session_report.rs:809`) and the socket variable does not
  survive, so the provider falls back to the default socket and the session
  overlays through the system `agentharborfsd` (and whatever host binary that
  daemon was started with). To field-test a locally-built host binary, drive it
  with a direct `agentharborfs-fuse-host --config … <mount>` mount (it runs your
  exact binary), or deploy the binary to the system daemon — do not assume the
  detached session picks up a per-shell socket override.

This runbook will be extended with Windows/Linux parity steps in the follow-up
milestones that add WinFSP and FUSE coverage. For now it captures the macOS
workflow needed to validate the R4 Milestone 1 deliverables.
