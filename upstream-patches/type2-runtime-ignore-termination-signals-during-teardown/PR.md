# Ignore termination signals while the FUSE daemon unmounts

## Summary

When the runtime's FUSE daemon gets `SIGTERM` at about the moment its last
client exits, it can die after it has stopped serving the mount and before it
has unmounted it. The mount point is then left in `/proc/mounts` with no
server: `stat` on it fails with "Transport endpoint is not connected" until
someone runs `fusermount -u`. This PR makes the daemon ignore `SIGHUP`,
`SIGINT`, `SIGTERM` and `SIGPIPE` from the moment its session loop returns
until it exits, so the teardown it has started always finishes. It adds
`tests/test-teardown-signals.py`, which reproduces the dead mount without the
change.

## The bug

In `src/runtime/runtime.c` on `main`:

1. `write_pipe_thread()` writes to the keepalive pipe until a write fails, and
   then calls `kill(fuse_pid, SIGTERM)`. When the last process holding the
   pipe's read end exits, the daemon therefore sends itself `SIGTERM`. Its
   next write can also raise `SIGPIPE` in that thread.
2. `fusefs_main()` runs `fuse_session_loop()` with libfuse's signal handlers
   installed. When the loop returns, it calls `fuse_remove_signal_handlers()`
   and only after that `sqfs_ll_unmount()`:

   ```c
   err = fuse_session_loop(ch.session);
   teardown_idle_timeout();
   fuse_remove_signal_handlers(ch.session);
   ...
   sqfs_ll_destroy(ll);
   sqfs_ll_unmount(&ch, fuse_cmdline_opts.mountpoint);
   ```

   `fuse_remove_signal_handlers()` gives `SIGHUP`, `SIGINT` and `SIGTERM` back
   their default action, which terminates the process, and does the same for
   `SIGPIPE`, which libfuse had pointed at a handler that does nothing.

3. Between those two calls, a second `SIGTERM` (one from whoever stopped the
   application, one from `write_pipe_thread()`), or the `SIGPIPE` of the
   keepalive thread, kills the daemon with the image still mounted. In libfuse
   3.15, `fuse_kern_unmount()` first closes `/dev/fuse`, then tries
   `umount2()`, then forks `fusermount3 -u -q -z` and waits for it, so the
   window lasts until that child has been started.

## Impact

A service manager triggers it on its own. systemd's default
`KillMode=control-group` sends `SIGTERM` to every process of a unit at once,
so an AppImage run as a systemd service, or in a session whose units are
stopped at logout, gets `SIGTERM` in the application and in the FUSE daemon
together. Each dead mount stays in `/tmp` until it is unmounted by hand, and
they accumulate. This may be what #99 ("AppImage not unmounting when running
as systemd service") describes: there the service is stopped when its main
process exits, which sends `SIGTERM` to the remaining daemon while the
keepalive thread sends its own.

## The fix

As soon as `fuse_session_loop()` returns, and before
`fuse_remove_signal_handlers()`, the daemon sets `SIGHUP`, `SIGINT`, `SIGTERM`
and `SIGPIPE` to `SIG_IGN`. They stay ignored until it exits.

- **Ignored rather than blocked.** A signal mask belongs to one thread, and
  the `SIGPIPE` is raised in `write_pipe_thread()`, so masking it in the main
  thread would not stop it. Dispositions are process-wide.
- **Not by keeping libfuse's handlers through the unmount**, for example by
  calling `fuse_remove_signal_handlers()` after `sqfs_ll_unmount()`:
  `sqfs_ll_unmount()` also destroys the session that `exit_handler()` refers
  to, so a signal during or after it would make the handler touch freed
  memory.
- `fuse_remove_signal_handlers()` only resets a signal whose handler is still
  libfuse's own, so it leaves `SIG_IGN` in place (and still clears its session
  pointer).
- The keepalive thread needs no change: its next write fails with `EPIPE`,
  and the `SIGTERM` it then sends is ignored.
- The `fusermount` child that performs the unmount inherits the ignored
  signals, so a `SIGTERM` to the whole group does not interrupt it either.
- The session loop, the mount and the error paths are unchanged. The daemon
  still stops on the first `SIGTERM`, or when the keepalive pipe breaks; only
  the teardown that follows can no longer be interrupted, except by `SIGKILL`.

The change touches only `fusefs_main()` and adds one helper just above it. It
applies unchanged on top of #154 and #138, which change other functions.

## Tests

`tests/test-teardown-signals.py` (Python 3, standard library only) builds a
small AppImage from a given runtime binary. Its `AppRun` records `$APPDIR`,
waits until the test has found the FUSE daemon, and then `exec`s `sleep`, so
the client is one process holding the keepalive pipe, as an application is.
The test runs three kinds of round:

- `both`: `SIGTERM` to the client and the daemon together;
- `storm`: the same, then `SIGTERM` to the daemon every millisecond until it
  exits (at most 2 s), which covers the window whenever it opens;
- `client-exit`: the client exits by itself, 0 to 30 ms after the daemon's
  storm begins (the `SIGPIPE` path).

After each round it counts a mount point that is still listed in
`/proc/self/mountinfo` while `stat` fails with `ENOTCONN`, and removes it with
`fusermount -u -z`. It exits 0 when no round left one, 1 when one did, and 2
when it cannot run. It needs `/dev/fuse`, a setuid `fusermount3` or
`fusermount` on `PATH`, and `mksquashfs`.

```sh
scripts/docker/build-with-docker.sh   # or any build of src/runtime
python3 tests/test-teardown-signals.py --rounds 100 out/runtime-x86_64
```

Results on x86_64 Linux 6.12, 100 rounds of each kind, with runtimes built
from this branch's base commit with and without the change (statically
linked with musl, libfuse 3.15.0 with `patches/libfuse/mount.c.diff`,
squashfuse 0.5.2, the Makefile's flags), and with the x86_64 binary of the
20251108 release:

| Runtime                         | `both`   | `storm`  | `client-exit` | Exit status |
| ------------------------------- | -------- | -------- | ------------- | ----------- |
| base commit, without the change | 14 / 100 | 53 / 100 | 22 / 100      | 1           |
| release 20251108 (`dd6cebe`)    | 17 / 100 | 76 / 100 | 5 / 100       | 1           |
| base commit, with the change    | 0 / 100  | 0 / 100  | 0 / 100       | 0           |

(dead mounts / rounds)

The test fails without the change and passes with it. It is written in
Python rather than shell because the second signal has to land within a
fraction of a millisecond; a shell version of the same test did not reproduce
the bug.

## Known limitations

- The runtimes above were not built with `scripts/docker/build-with-docker.sh`
  but with the same compiler flags and library versions in another build
  environment, so they are not byte-identical to CI's. The release binary
  `dd6cebe` is the one from the 20251108 release, unmodified.
- Only x86_64 was run. The change has no architecture-specific code.
- The test is not wired into `.github/workflows/build.yaml`: it needs
  `/dev/fuse`, a setuid `fusermount` and `squashfs-tools` on the runner, which
  the workflow does not install today. Happy to add a step if wanted.
- A daemon killed with `SIGKILL` (for example at the end of a service
  manager's stop timeout) can still leave a dead mount; nothing can prevent
  that. Neither does this change address #153 (helpers that still map files
  from the mount when it goes away), nor the start-up window between the
  mount and `fuse_set_signal_handlers()`.

## How it was found

An Electron application packaged as an AppImage and started as a systemd user
service left dead `/tmp/.mount_*` directories behind after some logouts and
`systemctl --user stop`s. Tracing the FUSE daemon showed it dying from the
default action of a second `SIGTERM` after `fuse_session_loop()` had returned.

<!-- PR: -->
