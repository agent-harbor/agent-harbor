# Daemon Development Workflow

This guide explains how to efficiently develop and test changes to the `ah-fs-snapshots-daemon` on macOS.

## Problem

The daemon requires root privileges to perform chroot, apply Seatbelt policies, and execute sandboxed processes with proper isolation. During development, constantly entering your sudo password for every rebuild slows down iteration.

## Solution: Passwordless Sudo for Development

We provide a sudo configuration that lets the daemon-related commands below run without a password prompt during development. It is equivalent to passwordless root for every process that runs as you (see [Security Considerations](#security-considerations)).

### One-Time Setup

Run this command once to configure passwordless sudo:

```bash
just setup-daemon-dev-sudo
```

You'll be prompted for your password **one time** during installation.

**What this does:**

- Creates `/etc/sudoers.d/agent-harbor-dev` with NOPASSWD entries for:
  - Running the daemon binary (`target/debug/ah-fs-snapshots-daemon`)
  - Stopping and starting a launchd-managed daemon (`launchctl stop`/`start`)
- **Scope**: the two daemon binaries by exact path, and `launchctl` subcommands for arguments matching `*agent-harbor*`
- **Validation**: The script validates sudoers syntax before installation to prevent lockout

**To remove later:**

```bash
sudo rm /etc/sudoers.d/agent-harbor-dev
```

### Development Commands

After setup, use these commands during development:

#### Restart daemon (stop, rebuild, start)

```bash
just restart-daemon-dev
```

This command:

1. Stops any running daemon instances
2. Rebuilds the daemon in debug mode (`cargo build -p ah-fs-snapshots-daemon`)
3. Starts the new daemon instance with proper configuration
4. Verifies the daemon is responsive

**No password prompt!**

#### Restart in release mode (for performance testing)

```bash
just restart-daemon-dev-release
```

Same as above but builds in release mode.

#### Stop daemon

```bash
just stop-daemon-dev
```

Stops the daemon without rebuilding.

#### View daemon logs

```bash
just logs-daemon-dev
```

Tails the daemon log file at `~/Library/Logs/agent-harbor/ah-fs-snapshots-daemon.log`.

### Typical Development Workflow

1. **One-time setup** (requires password):

   ```bash
   just setup-daemon-dev-sudo
   ```

2. **Make changes** to daemon code in `crates/ah-fs-snapshots-daemon/`

3. **Restart daemon** (no password):

   ```bash
   just restart-daemon-dev
   ```

4. **Run tests**:

   ```bash
   just test-agentharborfs-sandbox --test filesystem_isolation
   ```

5. **Check logs** if something fails:

   ```bash
   just logs-daemon-dev
   ```

6. **Iterate**: Repeat steps 2-5

### What Gets Passwordless Access?

Only these specific commands are allowed without password:

- `sudo /path/to/target/debug/ah-fs-snapshots-daemon [args]`
- `sudo /path/to/target/release/ah-fs-snapshots-daemon [args]`
  (if `$CARGO_TARGET_DIR` is set, the actual build path is under it instead of `target/`)
- `sudo launchctl [list|load|unload|start|stop] *agent-harbor*`

**Everything else still requires your password.** General `sudo` access is NOT granted.

Stopping a script-launched daemon is not among them: `just stop-ah-fs-snapshots-daemon`
signals only the PID the start script recorded, with `sudo -n kill` when the daemon
runs as root, and asks for your password once if sudo has no cached credentials. A
passwordless rule for that would have to be `kill` of any root process, so none is
installed. Earlier versions of the setup installed `sudo pkill -f ah-fs-snapshots-daemon`,
which matched every worktree's daemon; nothing uses it now, and rerunning
`just setup-daemon-dev-sudo` replaces the file without it.

### Security Considerations

**What it grants:**

- The daemon binaries are built by you, under `target/` or `$CARGO_TARGET_DIR`, so any process running as your user can replace one and then run it as root without a password. That includes build scripts, test fixtures and coding agents.
- Install it only on a machine where every process that runs as your user may have root.
- Other commands still require your password.

**Not for production:**

- This configuration is intended for **local development only**
- Do NOT deploy `/etc/sudoers.d/agent-harbor-dev` to production systems
- Production deployments should use proper service management (launchd, systemd)

### Troubleshooting

**"sudo: command not found" or "permission denied"**

- Make sure you ran `just setup-daemon-dev-sudo` first
- Check that `/etc/sudoers.d/agent-harbor-dev` exists
- Verify the file has correct permissions: `ls -l /etc/sudoers.d/agent-harbor-dev` (should be `-r--r-----`)

**Daemon fails to start**

- Check logs: `just logs-daemon-dev`
- Common issues:
  - Socket path already in use (stop existing daemon first)
  - Permissions on log directory
  - Missing dependencies

**Password still being requested**

- Verify sudoers file syntax: `sudo visudo -c -f /etc/sudoers.d/agent-harbor-dev`
- Check that the binary path in sudoers matches your actual build path
- Ensure you're on macOS (these commands are macOS-only)

### Manual Daemon Control (Without Just)

If you prefer to control the daemon manually:

```bash
# Build
cargo build -p ah-fs-snapshots-daemon

# Stop (signals only the daemon this worktree's start script recorded;
# never stop it by name -- other worktrees run their own daemons)
scripts/stop-ah-fs-snapshots-daemon.sh

# Start
sudo ./"${CARGO_TARGET_DIR:-target}"/debug/ah-fs-snapshots-daemon \
    --socket-path "$HOME/Library/Caches/agent-harbor/run/ah-fs-snapshots-daemon.sock" \
    --log-level debug \
    --log-to-file \
    --log-dir "$HOME/Library/Logs/agent-harbor"

# Check status
pgrep -f ah-fs-snapshots-daemon
ls -l "$HOME/Library/Caches/agent-harbor/run/ah-fs-snapshots-daemon.sock"

# View logs
tail -f ~/Library/Logs/agent-harbor/ah-fs-snapshots-daemon.log
```

### Related Documentation

- [Milestone 8: Daemon Development Workflow](../../Mac-AgentHarborFS-Sandbox-Tests.status.md#implementation-milestones) - Implementation status
- [FS Snapshots Daemon Server Code](../../crates/ah-fs-snapshots-daemon/src/server.rs) - Daemon implementation
- [Sandbox Launch Request Handling](../../crates/ah-fs-snapshots-daemon/src/server.rs#L460-L1163) - Chroot + Seatbelt + PTY relay logic
