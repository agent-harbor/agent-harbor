# Remove the extract-and-run directory when the runtime is built with musl

## Summary

After `--appimage-extract-and-run` (or `APPIMAGE_EXTRACT_AND_RUN=1`), the
runtime is meant to remove `$TMPDIR/appimage_extracted_<md5>` once the
application exits, unless `NO_CLEANUP` is set. As built, it never does: every
run leaves a complete copy of the image's contents behind, and the cleanup
reports success. `rm_recursive()` passes an `fd_limit` of 0 to `nftw()`, which
musl treats as "walk nothing". This PR passes a positive limit, makes a
failed removal stop the walk and be reported, and adds
`tests/test-extract-and-run-cleanup.sh`, which fails without the change.

## The bug

`main()` removes the directory after the child exits:

```c
if (getenv("NO_CLEANUP") == NULL) {
    if (!rm_recursive(prefix)) {
        fprintf(stderr, "Failed to clean up cache directory\n");
        ...
```

and `rm_recursive()` is

```c
int rv = nftw(path, &rm_recursive_callback, 0, FTW_DEPTH | FTW_MOUNT | FTW_PHYS);
return rv == 0;
```

1. **`fd_limit` is 0.** glibc's `nftw()` treats a limit below 1 as 1 and walks
   the whole tree (`io/ftw.c`, `data.maxdir = descriptors < 1 ? 1 :
descriptors`), which is why the dynamically linked AppImageKit runtime did
   remove the directory. musl's `nftw()` starts with
   `if (fd_limit <= 0) return 0;` (`src/misc/nftw.c`), so it visits nothing
   and reports success. The runtime is always linked statically with musl, so
   the cleanup never runs.
2. **A failed removal is reported as success.** `rm_recursive_callback()`
   returns `false`, that is 0, which tells `nftw()` to continue, when
   `remove()` or `rmdir()` fails. With `FTW_DEPTH` the parent's `rmdir()` then
   fails too, also returning 0, so `nftw()` returns 0 and the caller never
   prints "Failed to clean up cache directory". The same callback already
   returns 1 for `FTW_NS` and `FTW_DNR`.

`strace -f` of a runtime built from `main` shows `wait4` for the child and
then `exit_group(0)`, with no `unlink`, `rmdir` or even `stat` of the
directory in between. The released runtime (20251108, `dd6cebe`) leaves the
directory behind the same way.

## Impact

Each run with `--appimage-extract-and-run` or `APPIMAGE_EXTRACT_AND_RUN=1`
leaves the whole extracted image in `$TMPDIR` (`/tmp` by default), hundreds of
MiB for a typical desktop application. The name is the image's MD5, so the
same image reuses its directory, but every new version adds one. Users rely
on this mode where FUSE is not available (containers, CI), which is also where
a full `/tmp` hurts. `NO_CLEANUP` becomes meaningless, since the directory is
always kept.

## The fix

- **A positive `fd_limit`.** musl also uses `fd_limit` as the number of
  directory levels it descends (`do_nftw()` holds one descriptor per level,
  passes `fd_limit - 1` down and stops descending at 0), while glibc uses it
  only as the number of directories it keeps open and walks any depth. The
  limit is therefore set to `PATH_MAX / 2`: every level adds at least two
  characters to a path, so no tree that can be walked within `PATH_MAX` is
  deeper. With either libc, only as many descriptors as the tree has levels
  are ever open at once; glibc allocates one pointer per allowed descriptor.
  A small constant such as 64 would make musl skip the contents of anything
  deeper than 64 levels, and the `rmdir()` of the first directory it did not
  enter would then fail.
- **The callback returns 1 when `remove()` or `rmdir()` fails**, as it already
  does for `FTW_NS` and `FTW_DNR`. The walk stops at the first failure,
  `rm_recursive()` returns false, and `main()` prints "Failed to clean up cache
  directory" and, if the application exited 0, exits with 127, as it was
  written to. Carrying on after a failure instead would need state outside
  the callback (`nftw()` passes it no user data) and could not finish the
  removal anyway, since the failed entry's parent cannot be removed either.
- `FTW_DEPTH | FTW_MOUNT | FTW_PHYS` are unchanged: symbolic links are removed,
  never followed, and other file systems mounted inside are not entered.

## Tests

`tests/test-extract-and-run-cleanup.sh` builds small AppImages from a given
runtime binary and runs each in extract-and-run mode with `TMPDIR` set to a
private directory. It checks:

| Case            | What it runs                                                                                                                                                                    | Expected                                                   |
| --------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------- |
| `argument`      | `--appimage-extract-and-run`, `AppRun` exits 0                                                                                                                                  | directory removed, status 0                                |
| `variable`      | `APPIMAGE_EXTRACT_AND_RUN=1`, `AppRun` exits 0                                                                                                                                  | directory removed, status 0                                |
| `exit-status`   | `AppRun` exits 3                                                                                                                                                                | directory removed, status 3                                |
| `tree`          | 48 nested directories with a file at each level, a hard link, symbolic links to a file, to a directory, to nothing and to a file and a directory outside, files `AppRun` writes | directory removed, the link targets outside untouched      |
| `no-cleanup`    | `NO_CLEANUP=1`                                                                                                                                                                  | directory kept (passes with and without the change)        |
| `removal-fails` | `AppRun` leaves a directory without write permission behind                                                                                                                     | "Failed to clean up cache directory" on stderr, status 127 |

It needs `mksquashfs`, no FUSE, and a non-root user (root can remove entries
from a directory without write permission). It exits 0 when every case
passes, 1 when one fails, and 2 when it cannot run.

```sh
scripts/docker/build-with-docker.sh   # or any build of src/runtime
tests/test-extract-and-run-cleanup.sh out/runtime-x86_64
```

Results on x86_64 Linux 6.12, with runtimes built from this branch's base
commit with and without the change (statically linked with musl, libfuse
3.15.0 with `patches/libfuse/mount.c.diff`, squashfuse 0.5.2, the Makefile's
flags), and with the x86_64 binary of the 20251108 release:

| Runtime                         | Cases passed                    | Exit status |
| ------------------------------- | ------------------------------- | ----------- |
| base commit, without the change | `no-cleanup` only (5 of 6 fail) | 1           |
| release 20251108 (`dd6cebe`)    | `no-cleanup` only (5 of 6 fail) | 1           |
| base commit, with the change    | all 6                           | 0           |

Without the change, the four cleanup cases find the directory left behind,
and `removal-fails` exits 0 without a message. Each half of the change is
needed: with only the new `fd_limit`, `removal-fails` still exits 0 and
reports nothing; with the callback fixed but an `fd_limit` of 1, musl stops
one level down and `tree` fails.

## Known limitations

- The runtimes above were not built with `scripts/docker/build-with-docker.sh`
  but with the same compiler flags and library versions in another build
  environment. The release binary `dd6cebe` is the one from the 20251108
  release, unmodified.
- Only x86_64 was run. The change has no architecture-specific code.
- The test is not wired into `.github/workflows/build.yaml`, which runs no
  tests today; it needs only `squashfs-tools` on the runner. Happy to add a
  step if wanted.
- #157 (open) would restore directory modes from the image after extraction.
  With it, an image that contains a directory without owner write permission
  (for example `0555`) would make this cleanup fail and report it, because
  `rm_recursive()` does not add write permission before it removes a
  directory's entries. That is not a problem on `main`, where every extracted
  directory is `0700`, so this PR does not handle it.
- Two runs of the same image with the same `$TMPDIR` share one directory, and
  the first to exit removes it while the other may still read from it. That
  was already the glibc runtime's behaviour (AppImageKit) and is what `main()`
  intends; with this fix it applies to musl builds too. Callers that may
  overlap set `NO_CLEANUP=1` or give each run its own `$TMPDIR`. The six tests
  above run one invocation at a time. Per-run directories or reference
  counting would change the extract-and-run design and are out of scope here.

## How it was found

An extract-and-run start of an Electron application's AppImage left its
directory under `/tmp` after the application had quit. It reproduces with a
minimal image whose `AppRun` exits 0, with the 20251108 release binary and
with `main`.

<!-- PR: -->
