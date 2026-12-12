# Linux proof build of unpatched Electron v44.12.1 (2026-12-07)

<!-- cspell:words gclient libnotify libudev vpython sysroot -->

This is evidence for the [Agent Harbor Electron plan](../../2026-12-06-Agent-Harbor-Electron.milestones.org).
On 2026-12-07 the unpatched Electron v44.12.1 linux-x64 release was built from source
on the Linux build executor, to prove the build before AHE-M1 (requested by voice-mgr).
These are the scripts as they ran and the timings they recorded. They are not AHE-M1's
`electron-build.yml`: AHE-M1 still writes that workflow, test-first, under
[Agent-Harbor-Electron.md § Build and Release](../../../specs/Agent-Harbor-Electron.md#build-and-release).
The scripts are the starting point and record what that workflow needs on a NixOS
executor.

## Files

| File                            | What it is                                                                                                                                                                                                                                                           |
| ------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `fhs.nix`                       | A `buildFHSEnv` for Chromium's and Electron's prebuilt host tools (clang, gn, ninja, node), which expect `/lib64/ld-linux-x86-64.so.2` and a glibc userland that NixOS lacks. The build's target libraries come from Chromium's own Debian sysroot.                  |
| `phase.sh`                      | One phase (`sync`, `build` or `zip`), run inside the FHS environment: depot_tools and `gclient sync --no-history` at `refs/tags/v44.12.1`, then `gn gen` with `//electron/build/args/release.gn`, then `ninja electron` and `electron:electron_dist_zip`, at 8 jobs. |
| `run.sh`                        | Runs each phase through the host's `heavy-slot` under `systemd-run --scope -p MemoryMax=30G -p MemorySwapMax=0`, and records start, end, exit status, free disk and tree size in `timeline.log`, with GNU `time -v` output per phase.                                |
| `results/timeline.txt`          | The phases as they ran, including the three failed `build` starts (below); the script writes it as `timeline.log`. `timeline-first-sync.txt` is the first sync attempt.                                                                                              |
| `results/{sync,build,zip}.time` | GNU `time -v` for the last run of each phase. `build.time` covers only the final 1 h 03 min run.                                                                                                                                                                     |

## Result

- `dist.zip`: 123,504,973 bytes, SHA-256
  `e80353ca7e713bdd6b7b317f5a2fbce77901c3411394c42b92a3abebcbb72542`.
  - `electron --version` prints `v44.12.1`.
  - `process.versions` gives Node.js 24.23.0, V8 15.2.124.45-electron.0 and Electron
    44.12.1.
- **Time.** The sync took 41 min 43 s. The compile and link took about 5 h 46 min of
  wall time: 4 h 43 min to step 45,251 of 45,988, then 1 h 03 min for the 4,651 steps
  that remained after `gn gen` re-ran. The zip took 1 min 18 s. The executor was at
  load 35 to 43 on 32 cores throughout, so an unloaded build is faster.
- **Memory.** The largest single process peaked at 30.1 GB in the sync and 29.8 GB in
  the build, under the 30 GB cap; the zip took 2 GB.
- **Disk.** The tree reached 89 GB: 60 GB after the sync (including a 27 GB git
  cache), and 30 GB of `out/`.

The tree was deleted after the build.

## What the workflow needs on NixOS

Each item cost one failed run:

1. **An FHS environment** for the prebuilt host tools (`fhs.nix`).
2. **`gcc`, `make` and headers in it.** Electron's yarn `DEPS` hook builds the native
   addons of its spec fixtures with node-gyp, and the first sync failed with
   `not found: make`.
3. **`.git/packed-refs` and the release tag** in `src/electron`. Electron's `BUILD.gn`
   reads `packed-refs` (`script/get-git-ref-paths.py`) and derives its version from the
   tag, and a `--no-history` checkout has neither (`phase.sh` creates both after the
   sync).
4. **No `concurrent_links` with ThinLTO.** The release args enable ThinLTO, and
   `//build/toolchain/concurrent_links.gni` asserts that `concurrent_links` is not set
   with it.
5. **`PKG_CONFIG_PATH` unset for the build.** The FHS environment's value makes
   `pkg-config` return the host's Nix-store `.pc` files ahead of Chromium's sysroot
   (`PKG_CONFIG_LIBDIR`), so `libnotify_loader` failed with `'glib.h' file not found`.
6. **`libudev` to run the result.** The built `electron` links `libudev.so.1`, which
   the FHS environment does not carry.
