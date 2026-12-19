# Daemon Development Workflow

This guide explains how to efficiently develop and test changes to the `ah-fs-snapshots-daemon` on macOS.

## Problem

The daemon requires root privileges to perform chroot, apply Seatbelt policies, and execute sandboxed processes with proper isolation. During development, constantly entering your sudo password for every daemon start slows down iteration.

## Solution: A Root-Owned Copy per Worktree

Each worktree has a root-owned installed copy of the daemon, and only that copy runs as root without a password. Starting, stopping and restarting the daemon needs no password; refreshing the copy from a new build does. No process that runs as you can become root through it (see [Security Considerations](#security-considerations)).

> ☐ Not built yet: `just setup-daemon-dev-sudo` still names the daemon binaries in the build directory ([issue](../../issues/2026-11-30-the-daemon-development-sudoers-rule-grants-passwordless-root-through-a-binary-path-the-developers-own-build-writes.org)).

### One-Time Setup

Run this command once to configure passwordless sudo:

```bash
just setup-daemon-dev-sudo
```

You'll be prompted for your password **one time** during installation.

**What this does:**

- Creates the worktree's root-owned directory `/usr/local/libexec/agent-harbor-dev/<worktree-id>/`, where `<worktree-id>` is the first 16 hex digits of the SHA-256 of the worktree's path (`ah_workspace_id` in `scripts/lib/cargo-target-root.sh`).
- Creates `/etc/sudoers.d/agent-harbor-dev-<worktree-id>` with one NOPASSWD entry: that directory's `ah-fs-snapshots-daemon`, with the arguments `just restart-daemon-dev` passes.
- **Validation**: The script validates sudoers syntax before installation to prevent lockout

Run it once in each worktree that starts a daemon.

**To remove later:**

```bash
sudo rm /etc/sudoers.d/agent-harbor-dev-<worktree-id>
sudo rm -r /usr/local/libexec/agent-harbor-dev/<worktree-id>
```

### Development Commands

After setup, use these commands during development:

#### Restart daemon (stop, rebuild, start)

```bash
just restart-daemon-dev
```

This command:

1. Stops this worktree's running daemon
2. Rebuilds the daemon in debug mode (`cargo build -p ah-fs-snapshots-daemon`)
3. When the build differs from the installed copy, refreshes the copy with `sudo install -o root -g wheel -m 0755`, which asks for your password
4. Starts the installed copy with proper configuration
5. Verifies the daemon is responsive

A restart whose build matches the installed copy asks for no password.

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

3. **Restart daemon** (your password only when the build changed):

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

Only each worktree's installed copy of the daemon, `/usr/local/libexec/agent-harbor-dev/<worktree-id>/ah-fs-snapshots-daemon`, with the arguments `just restart-daemon-dev` passes, runs without a password. `just setup-daemon-dev-sudo` creates that directory and its `NOPASSWD` rule once per worktree. `just restart-daemon-dev` refreshes the copy from a new build with `sudo install -o root -g wheel -m 0755`, which asks for your password. No `NOPASSWD` rule names a file you can write.

A session that works on the daemon itself, and so must rebuild and reinstall it without a prompt, is given broader sudo rights by the operator for that session only, through a separate sudoers drop-in removed when the session ends.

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

- Root for the installed daemon copy only, with fixed arguments. The copy and its directory are owned by root, so a process running as your user (a build script, a test fixture, a coding agent) can run that daemon but cannot replace it.
- Replacing the copy needs your password, so a new build reaches root only when you approve it.
- Other commands still require your password.

**Not for production:**

- This configuration is intended for **local development only**
- Do NOT deploy `/etc/sudoers.d/agent-harbor-dev-<worktree-id>` to production systems
- Production deployments should use proper service management (launchd, systemd)

### Troubleshooting

**"sudo: command not found" or "permission denied"**

- Make sure you ran `just setup-daemon-dev-sudo` first
- Check that `/etc/sudoers.d/agent-harbor-dev-<worktree-id>` exists
- Verify the file has correct permissions: `ls -l /etc/sudoers.d/agent-harbor-dev-<worktree-id>` (should be `-r--r-----`)

**Daemon fails to start**

- Check logs: `just logs-daemon-dev`
- Common issues:
  - Socket path already in use (stop existing daemon first)
  - Permissions on log directory
  - Missing dependencies

**Password still being requested**

- Verify sudoers file syntax: `sudo visudo -c -f /etc/sudoers.d/agent-harbor-dev-<worktree-id>`
- Check that the path in this worktree's sudoers file matches its installed copy (`/usr/local/libexec/agent-harbor-dev/<worktree-id>/`)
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

- [Milestone 8: Daemon Development Workflow](../archive/milestone-status/2026-03-11-Mac-AgentHarborFS-Sandbox-Tests.md#implementation-milestones-each-must-be-verifiable-by-automated-tests) - Historical workflow
- [FS Snapshots Daemon Server Code](../../crates/ah-fs-snapshots-daemon/src/server.rs) - Daemon implementation
- [Sandbox Launch Request Handling](../../crates/ah-fs-snapshots-daemon/src/server.rs#L460-L1163) - Chroot + Seatbelt + PTY relay logic
