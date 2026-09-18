# AH CLI: Daemon Activation and Package Hooks

[← Back to CLI Overview](README.md)

---

### 0) Daemon Activation and Package Hooks

Package managers and installers use a daemon activation command to publish a
newly installed Agent Harbor version for future invocations and, when a daemon
is already running, to request the hot-upgrade handoff. This command is a
package-manager-neutral boundary: it understands installed Agent Harbor version
directories, activation-store metadata, daemon PID/socket discovery, and daemon
handoff. It does **not** understand how a package manager stages, pins, or
garbage-collects those installed files.

#### ah daemon activate-installed-version

```text
ah daemon activate-installed-version [OPTIONS]
```

DESCRIPTION

Activate a complete installed Agent Harbor version and make it current for new
daemon/session processes. If the current daemon PID file names a live old
daemon, the command starts the new version's daemon binary with the hot-upgrade
handoff flags and passes through the advertised sockets from the PID file. The
current pointer is published after the successor daemon has taken over the PID
file; if the successor fails before takeover, activation fails and the previous
current pointer remains in place. If no daemon is running, activation succeeds
after publishing the current version.

This command is intended for package activation hooks, Home Manager activation
scripts, Homebrew post-install/upgrade hooks, app first-launch activation, and
Windows installer/app activation helpers. It is safe to run repeatedly for the
same installed version.

OPTIONS

- `--installed-version-dir <PATH>`: Complete Agent Harbor version directory to
  activate. The directory must contain the daemon binary and every file needed
  by future daemon/session processes.
- `--activation-store <PATH>`: Mutable Agent Harbor activation store. Defaults
  from `AH_ACTIVATION_STORE` when set.
- `--storage-mode <managed|external-immutable>`: How lifecycle is owned.
  `managed` means the directory is under the activation store and Agent Harbor
  cleanup may remove it after live references drain. `external-immutable` means
  a package manager owns the directory and Agent Harbor only records references.
- `--version-id <ID>`: Stable installed-version identifier. Required for
  `managed`; optional for `external-immutable` when the directory basename is
  sufficient for diagnostics.
- `--runtime-channel <NAME>`: Package channel or installer family such as
  `nix`, `native-linux`, `portable-linux`, `appimage`, `homebrew`, `macos-app`, or
  `windows-msi`. Defaults to `package`.
- `--daemon-bin <PATH>`: Daemon-capable `ah` binary to probe and start. Defaults
  to `<installed-version-dir>/bin/ah`.
- `--runtime-pin <PATH>`: Optional package-manager-owned pin that keeps an
  external immutable version alive while this daemon generation is running. Nix
  passes an indirect GC root here; other package managers may omit it.
- `--pid-file <PATH>`: Hidden package/test override for daemon PID discovery.
- `--control-sock <PATH>`: Hidden package/test override when the PID file cannot
  provide a control socket.

ARGUMENTS

None.

Examples

```bash
# Nix/Home Manager: package manager owns the immutable store path and GC root.
ah daemon activate-installed-version \
  --installed-version-dir /nix/store/hash-agent-harbor \
  --storage-mode external-immutable \
  --runtime-channel nix \
  --activation-store "$XDG_STATE_HOME/agent-harbor/activation-store" \
  --runtime-pin "$XDG_STATE_HOME/agent-harbor/nix-gcroots/daemon-hash"

# Native Linux: package hook has already copied the payload into the activation store.
ah daemon activate-installed-version \
  --installed-version-dir /var/lib/agent-harbor/versions/1.2.3 \
  --storage-mode managed \
  --version-id 1.2.3 \
  --runtime-channel native-linux \
  --activation-store /var/lib/agent-harbor

# Portable Linux tarball: user extracted an immutable side-by-side payload.
ah daemon activate-installed-version \
  --installed-version-dir "$HOME/opt/agent-harbor/agent-harbor-portable-1.2.3-x86_64-linux" \
  --storage-mode external-immutable \
  --runtime-channel portable-linux \
  --activation-store "$XDG_STATE_HOME/agent-harbor/activation-store"

# Linux AppImage: user created an immutable side-by-side AppImage root.
ah daemon activate-installed-version \
  --installed-version-dir "$HOME/.local/share/agent-harbor/versions/agent-harbor-appimage-1.2.3-x86_64-linux" \
  --storage-mode external-immutable \
  --runtime-channel appimage \
  --activation-store "$XDG_STATE_HOME/agent-harbor/activation-store"
```

Package integrations must not call this command before their installed-version
directory is complete and validated. The command may probe executable bits and
`ah --version`, but installer-specific checks such as package signatures,
code-signing identities, Nix GC roots, Homebrew cleanup policy, LaunchDaemon
installation, or MSI file-lock behavior remain the installer's responsibility.

#### ah daemon cleanup-installed-version

```text
ah daemon cleanup-installed-version [OPTIONS]
```

DESCRIPTION

Clean up or probe an installed Agent Harbor version through the activation
store. The command refuses the current managed version and refuses any root with
live daemon, runner, mount, mapped-shim, voice, or external references. When
cleanup is blocked, it prints the blocking reference id, kind, PID when known,
referenced root, and GC root when present.

For `managed` storage, Agent Harbor owns the directory under the activation
store and may remove it after it is no longer current and no live references
point at it. For `external-immutable` storage, the package manager owns the
directory; the command checks live blockers and then reports that the root is
not managed without deleting package-owned files.

OPTIONS

- `--activation-store <PATH>`: Mutable Agent Harbor activation store. Defaults
  from `AH_ACTIVATION_STORE` when set.
- `--storage-mode <managed|external-immutable>`: Lifecycle ownership for the
  cleanup request.
- `--version-id <ID>`: Managed installed-version identifier to remove. Required
  for `managed`.
- `--installed-version-dir <PATH>`: External immutable installed-version
  directory to probe. Required for `external-immutable`.

Examples

```bash
# Remove an old managed native Linux activation-store version after references drain.
ah daemon cleanup-installed-version \
  --storage-mode managed \
  --version-id 1.2.2 \
  --activation-store /var/lib/agent-harbor

# Probe a Nix store path before allowing package-manager garbage collection.
ah daemon cleanup-installed-version \
  --storage-mode external-immutable \
  --installed-version-dir /nix/store/hash-agent-harbor \
  --activation-store "$XDG_STATE_HOME/agent-harbor/activation-store"

# Probe an old portable tarball extraction before user-owned cleanup.
ah daemon cleanup-installed-version \
  --storage-mode external-immutable \
  --installed-version-dir "$HOME/opt/agent-harbor/agent-harbor-portable-1.2.2-x86_64-linux" \
  --activation-store "$XDG_STATE_HOME/agent-harbor/activation-store"
```

#### ah daemon autostart / ah daemon remote-tasks

```text
ah daemon autostart    <enable|disable|status> [--json]
ah daemon remote-tasks <enable|disable|status> [--json]

DESCRIPTION
  The two user-facing switches for how Agent Harbor runs on this computer.
  Onboarding presents both as checkboxes, on by default; these commands are the
  CLI surface for toggling them later, inspecting their live state, or scripting
  them in headless setups.

  Each switch is backed by a native platform mechanism, not an Agent Harbor
  process running as a watchdog: `autostart` creates, rewrites, or deletes the
  per-user login registration the OS supervisor runs at login; `remote-tasks`
  writes a config key and reconciles a data row. Neither prompts for a
  password. The full mode model — including the modes onboarding does not ask
  about, quick-launch shortcuts and always-on voice — is in Auto-Daemonization.md
  §"Resident modes".

ah daemon autostart
  "Start Agent Harbor automatically when this computer starts."

  Activates the per-user login registration so the daemon, and the Tier-1
  launcher and tray it hosts, come up without the user asking. With it off,
  every `ah` command still spawns the daemon on demand — that is the floor, not
  an error.

  Platforms:
    macOS    ~/Library/LaunchAgents/com.agentharbor.daemon.plist
    Linux    $XDG_CONFIG_HOME/systemd/user/<unit> + systemctl --user enable --now
    Windows  HKCU\Software\Microsoft\Windows\CurrentVersion\Run

  On Linux with user lingering disabled the command reports that Agent Harbor
  will start at login rather than at boot and prints the `loginctl enable-linger`
  command; it never runs it, because lingering is a system-level policy change.

ah daemon remote-tasks
  "Let me start tasks on this computer from anywhere."

  Controls whether the daemon keeps an automatic executor enrollment live with
  the server you are signed in to, so agent sessions can be started here from
  the web dashboard or another machine (Executor-Enrollment.md §2.4). Sets
  `daemon.accept-remote-tasks` and pokes the running daemon to reconcile
  immediately.

  Turning it off does NOT make the machine local-only: the platform session,
  credential sync, the fleet view, and `ah session attach` to sessions on other
  machines all keep working. This machine simply contributes no capacity. It
  does not affect `ah enroll install` rows, which stay operator-managed.

  `status` reports enabled | disabled | not-signed-in | policy-denied, plus the
  live enrollment state when there is one.

OPTIONS
  --json                     Emit the mode report as JSON instead of text. The
                             report carries the resolved state of the mode, not
                             an echo of the request, so a change that could not
                             be applied is visible rather than assumed.

SHARED NOTES
  - No privilege escalation, ever. A platform with no non-elevating per-user
    mechanism reports `unsupported` for `autostart`; `enable` then fails with
    that reason rather than escalating.
  - `enable` is idempotent and self-healing: a registration pointing at a stale
    binary path (after an upgrade or a new Nix generation) is rewritten in
    place on the next `enable` or daemon start.
  - `status` reports what the platform supervisor and the daemon actually say,
    not what AH last wrote — a registration removed behind AH's back reads
    `disabled`, and a build whose package ships no resident unit reads
    `unmanaged`.
  - Both off is a supported configuration. Nothing in the product treats it as
    an error state to nag about.
  - `autostart` is orthogonal to `daemon.idleTimeoutSecs`: a machine may start
    the daemon at login and still let it idle out.
```

---
[← Back to CLI Overview](README.md)

