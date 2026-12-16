# Agent Harbor's Electron patch series

The patches `electron/build.py patch` applies, with `git am`, on the upstream
commit `electron/build.toml` names (specs/Agent-Harbor-Electron.md § Patch set).

- Each patch is `NNNN-<name>.patch`, made with `git format-patch`, applied in
  name order. Its header says what it changes, why, and which test covers it.
- Every patch applies or the build fails. A file here that is neither this
  README nor a `NNNN-*.patch` is refused, so a misnamed patch cannot be skipped.
- Changing the series on the same upstream version needs a new build id: bump
  `ah_build` in `electron/build.toml`.

The series is empty: AHE-M1 builds unpatched upstream. The ah-node gate
(AHE-M3) is the first patch.
