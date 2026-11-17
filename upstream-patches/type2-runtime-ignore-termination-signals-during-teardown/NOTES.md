# Notes for the reviewer (not published)

**Upstream project:** AppImage/type2-runtime.
**Kind:** defect fix with a regression test.
**Status:** READY TO REVIEW. Not submitted; no upstream issue or PR exists.
Nothing has been created on AppImage/type2-runtime.
**Base commit:** `fedfad51acc2860b2916a1eef32ba4a500ff31ef` (upstream `main`,
2026-11-16; also the head on that day, so `--against-head` checks the same
commit).
**Patch:** `0001-Ignore-termination-signals-while-the-FUSE-daemon-unm.patch`,
one commit (`a5a04ad5d0ee044b643d90af01455c3afeacc946` on the fork):
`src/runtime/runtime.c` +24, `tests/test-teardown-signals.py` +334.
**Signed-off-by:** Zahary Karadjov <zahary@agent-harbor.com>, the git identity
configured on the host where the series was cut (`~/.gitconfig`). The address
is allowed by the `forbid` look-ahead on purpose (policy section 3.3).
**Order in the series:** first of two (`../SERIES.md`); depends on nothing and
can be submitted alone.
**Verification:** `./verify.sh` (exit 0 fixed, 1 reproduced, 2 inconclusive).

## Is it the change we run?

Yes. `nix/appimage-runtime.nix` pins agent-harbor/type2-runtime
`54e022d9a6a52f623c66b086e86a8e25e0cc2e6a` (branch `agent-harbor-runtime`),
whose first commit is exactly this patch's commit. The `runtime.c` hunk is
byte for byte the one of the earlier fork commit `a7e83f3` (branch
`ignore-termination-signals-during-teardown`, pinned until 2026-11-16), which
had no test and no sign-off; this commit adds both and extends the message.

## Evidence

`./verify.sh` with `RELEASE_RUNTIME` set to the x64 runtime of the 20251108
release (`dd6cebe`), 100 rounds of each kind (`both`, `storm`,
`client-exit`), exit 0 "FIXED":

| Run                            | Unpatched  | Release   | Patched |
| ------------------------------ | ---------- | --------- | ------- |
| Author, 2026-11-16             | 14, 53, 22 | 17, 76, 5 | 0, 0, 0 |
| Independent review, 2026-11-16 | 6, 91, 1   | 0, 94, 5  | 0, 0, 0 |

(dead mounts per kind; PR.md quotes the author's run.)

## Prior art (searched 2026-11-16)

`gh search issues --repo AppImage/type2-runtime --include-prs` for:
`SIGTERM`, `SIGPIPE`, `signal handler`, `Transport endpoint`, `ENOTCONN`,
`dead mount`, `unmount`, `mount point`, `fusermount`, `systemd`, `logout`,
`leftover`, `/tmp`.

- Nothing reports this race or proposes this fix.
- #99 (open, 2024-11-23) "AppImage not unmounting when running as systemd
  service": mounts left in `/tmp` when the AppImage is a systemd service;
  undiagnosed in 14 comments. Plausibly this race (the unit is stopped when
  its main process exits, so the daemon gets `SIGTERM` from systemd and from
  `write_pipe_thread()`). PR.md says "may be".
- #92 (open) "AppImage orphan survives main process exit"; #93 (merged
  2024-11-28) "auto_unmount", reverted by #134 (merged 2025-10-21). A
  different lifetime problem; not this window.
- #154 (open, head `9dc5b93`) "Keep FUSE mount alive while processes still
  use it" and #138 (open, head `38a08cc`) "Fix orphaned FUSE daemon process
  after AppImage exit" change other functions; this patch applies on both
  (checked with `git apply --check` on 2026-11-15).
- #153 (open) SIGBUS in Electron helpers when the mount goes away at quit:
  related symptom of the same teardown, not addressed (PR.md says so).

Re-run the search before submitting.

## Known limitations (also in PR.md)

- Not built with upstream's Docker/chroot scripts; our Nix restatement of
  them (`nix/appimage-runtime.nix`) with nixpkgs' musl, zstd, zlib and
  mimalloc. The release binary of 20251108 is upstream's own.
- x86_64 only.
- Not wired into upstream CI (needs `/dev/fuse`, a setuid `fusermount` and
  `squashfs-tools` on the runner).
- The test is Python, not shell: a bash port with the same rounds left 0 dead
  mounts in 100+ control rounds while the Python version leaves them in most
  `storm` rounds. The bash port's second signal arrived either before the
  handlers were removed (about 85 microseconds) or after `fusermount` had been
  forked (about 1.3 ms); the Python one lands at about 200 microseconds.
