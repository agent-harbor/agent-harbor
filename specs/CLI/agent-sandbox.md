# AH CLI: Sandbox (`ah agent sandbox`)

[← Back to CLI Overview](README.md)

---

Runs one command in a local sandbox. By default the sandbox is set up in this
process. With `--via-daemon` or `--detach` the command runs as a **sandbox
job** of the local daemon instead.

Domain specifications this interface delegates to:

- Isolation model and profiles: [Sandbox-Profiles](../Sandbox-Profiles.md),
  [Local-Sandboxing-on-Linux](../Sandboxing/Local-Sandboxing-on-Linux.md),
  [macOS](../Sandboxing/Local-Sandboxing-on-macOS.md),
  [Windows](../Sandboxing/Local-Sandboxing-on-Windows.md).
- Sandbox jobs (lifecycle, TTL, cleanup, the REST endpoints `--via-daemon`
  uses): [Direct-Sandbox-Launch](../REST-Service/Direct-Sandbox-Launch.md).
- Daemon discovery and on-demand start: [Auto-Daemonization](../Auto-Daemonization.md).

## ah agent sandbox

```text
ah agent sandbox [OPTIONS] [--] <COMMAND>...

DESCRIPTION
  Run COMMAND in a local sandbox. CLI flags override the [sandbox] section of
  the layered configuration (AH_SANDBOX_* environment variables, repo, user
  and system config files).

  With --via-daemon, the local daemon is started if it is not already running.
  The command is launched as a sandbox job, its stdout and stderr are streamed
  here, and this command exits with the job's exit status. Ctrl-C destroys the
  job. Piped (non-terminal) stdin of up to 1 MiB and this process's environment
  are forwarded to the job. The daemon runs the job through the same sandbox
  launcher as the direct path, always in static mode with the escape hatch
  disabled.

OPTIONS
  --type <SANDBOX_TYPE>          Sandbox type; only `local` is supported
                                 (default: local).
  --mode <dynamic|static>        dynamic: interactive read allow-list with
                                 supervisor prompts; static: read-only with
                                 blacklists, no interactive gating.
  --allow-network <BOOL>         Allow internet access (slirp4netns on Linux).
  --allow-containers <BOOL>      Enable container device access.
  --allow-vms <BOOL>             Permit nested VM workloads.
  --allow-kvm <BOOL>             Enable /dev/kvm access for VMs.
  --seccomp <BOOL>               Enable dynamic filesystem access control.
  --debug <BOOL>                 Enable debugging operations in the sandbox.
  --mmap-exec-policy <allow|deny-with-allowlist|deny>
                                 Policy for executable mmaps.
  --mmap-exec-allow <PATH>       Allowlist entry for deny-with-allowlist
                                 (repeatable).
  --tmpfs-size <SIZE>            Size of the isolated /tmp (e.g. 256m, 1G).
  --pids-max <N>                 Maximum processes in the sandbox.
  --memory-max <SIZE>            Memory limit (e.g. 2G).
  --memory-high <SIZE>           Memory high watermark.
  --cpu-max <"QUOTA PERIOD">     CPU quota, e.g. "80000 100000".
  --mount-rw <PATH>              Additional writable bind mount (repeatable).
  --overlay <PATH>               Path promoted to a copy-on-write overlay
                                 (repeatable).
  --blacklist <PATH>             Path hidden in static mode (repeatable).
  --agentharborfs-socket <PATH>  Reuse an existing AgentHarborFS daemon.
  --no-escape                    Disable the supervisor escape hatch.
  --branch <BRANCH_ID>           Reuse an existing AgentHarborFS branch.
  --via-daemon                   Run as a sandbox job of the local daemon
                                 (auto-started). ENV: AH_SANDBOX_VIA_DAEMON=1.
  --detach                       Like --via-daemon, but print the created
                                 sandbox job as JSON and return immediately.
  --ttl <SECONDS>                Job lifetime (--via-daemon/--detach); the job
                                 is destroyed when it elapses. Server default
                                 when omitted.
  --job-name <NAME>              Job name, unique among live jobs
                                 (--via-daemon/--detach).
  --label <KEY=VALUE>            Job label (--via-daemon/--detach; repeatable).

  With --via-daemon/--detach, the options that only make sense for an
  interactive in-process sandbox are rejected with an error rather than
  ignored: --mode dynamic, --allow-vms, --seccomp, --debug, --mmap-exec-*,
  --mount-rw, --overlay, --blacklist, --agentharborfs-socket, --branch.

EXIT STATUS
  0 when COMMAND succeeded; 1 when it failed (its own code is reported on
  stderr as "Child process exited with code N"). The same status is reported
  with --via-daemon. With --detach: 0 once the job is created.
```

EXAMPLES:

```bash
# In-process sandbox
ah agent sandbox --allow-network yes -- curl https://example.com

# The same command as a daemon sandbox job (auto-starts the daemon)
ah agent sandbox --via-daemon --allow-network yes -- curl https://example.com

# Fire-and-forget job with a lifetime and labels; prints the job JSON
ah agent sandbox --detach --ttl 3600 --job-name build-42 --label pool=ci -- make test
```
