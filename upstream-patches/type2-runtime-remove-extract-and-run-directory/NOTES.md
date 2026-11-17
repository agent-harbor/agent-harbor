# Notes for the reviewer (not published)

<!-- cspell:ignore runtim -->

**Upstream project:** AppImage/type2-runtime.
**Kind:** defect fix with a regression test.
**Status:** READY TO REVIEW. Not submitted; no upstream issue or PR exists.
Nothing has been created on AppImage/type2-runtime. Operator decision of
2026-11-16 (Zahary Karadjov): fix it in our fork with a regression test and
offer it upstream as a second small PR, separate from the teardown PR.
**Base commit:** `fedfad51acc2860b2916a1eef32ba4a500ff31ef` (upstream `main`,
2026-11-16; also the head on that day).
**Patch:** `0001-Remove-the-extract-and-run-directory-when-the-runtim.patch`,
one commit (`f7c8a55b505cf65b614409d18c037e0c27debad7` on the fork, branch
`remove-extract-and-run-directory`): `src/runtime/runtime.c` +8 -3,
`tests/test-extract-and-run-cleanup.sh` +207.
**Signed-off-by:** Zahary Karadjov <zahary@agent-harbor.com>, the git identity
configured on the host where the series was cut (`~/.gitconfig`).
**Order in the series:** second of two (`../SERIES.md`); depends on nothing and
can be submitted alone.
**Verification:** `./verify.sh` (exit 0 fixed, 1 reproduced, 2 inconclusive).

## Is it the change we run?

Yes. The pinned fork commit `54e022d9a6a52f623c66b086e86a8e25e0cc2e6a` is this
commit cherry-picked onto the teardown commit; the diff is identical (the two
touch different functions and files).

## Why this shape (also in PR.md)

- `fd_limit` `PATH_MAX / 2`: musl reads `fd_limit` as a depth limit
  (`do_nftw` recurses with `fd_limit - 1` and does not descend at 0;
  musl 1.2.5 `src/misc/nftw.c`), glibc as the number of open directory
  streams (glibc 2.42 `io/ftw.c`: `maxdir = descriptors < 1 ? 1 : descriptors`,
  one pointer each, heap). Descriptors actually held equal the depth with
  both.
- Return 1 from the callback on a failed `remove()`/`rmdir()`, as its
  `FTW_NS`/`FTW_DNR` cases already do. Rejected: continuing and recording the
  failure (needs a global: `nftw` has no user pointer; the parent's `rmdir`
  fails anyway).
- Mutations, each killed by the intended case of our test
  (`tests/appimage_runtime_extract_cleanup_test.py`): only the `fd_limit`
  change (callback unchanged) fails `removal-fails` (exit 0, nothing
  reported); `fd_limit` 1 with the callback fixed fails `tree` (48 levels).

## Evidence

`./verify.sh` with `RELEASE_RUNTIME` set to the x64 runtime of the 20251108
release (`dd6cebe`), exit 0 "FIXED", in the author's run and again in the
independent review's (2026-11-16): the unpatched build and the release binary
fail five of six cases (all but `no-cleanup`; `removal-fails` exits 0 without
a message), exit 1; the patched build passes all six (`removal-fails` exits
127), exit 0.

## Prior art (searched 2026-11-16)

`gh search issues --repo AppImage/type2-runtime --include-prs` for: `nftw`,
`rm_recursive`, `appimage_extracted`, `NO_CLEANUP`, `extract-and-run`,
`extract and run`, `extracted`, `cleanup`, `not removed`, `not deleted`,
`delete`, `remove`, `temporary`, `disk space`, `musl`, `fd_limit`.

- Nothing reports the leftover directory or the `nftw` limit.
- #157 (open, 2026-10-14) "Apply stored directory modes after extraction":
  touches `extract_appimage()`, not `rm_recursive()`. Interaction recorded in
  PR.md's Known limitations: with #157, a `0555` directory in an image would
  make this cleanup fail (now reported).
- #152 (merged 2026-09-28, `8f39b89`) "Create directories for extraction with
  mode 0700", #107, #65/#64 (documenting extract-and-run), #23, #14, #96:
  extract-and-run issues unrelated to the cleanup.
- #116 (closed) "25% increase in launch time due to statically linked musl"
  and #81: the musl build itself, not this.

Re-run the search before submitting.
