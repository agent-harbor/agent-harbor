# Prepared upstream pull requests

Bundles prepared under metacraft-dev-guidelines
`policies/preparing-prs-for-internal-review.md`. Each directory holds
`bundle.toml`, `PR.md` (the public title and body), the `git format-patch`
series, `verify.sh` and `NOTES.md` (for us only: status, evidence, prior art).
Nothing here is submitted until a named reviewer has approved the bundle with
`submit-prepared-pr --approve`.

## AppImage/type2-runtime

Two independent fixes to `src/runtime/runtime.c`, each with its regression
test. Both are cut on `main` at `fedfad51acc2860b2916a1eef32ba4a500ff31ef`
(the head on 2026-11-16) and both apply there alone; they touch different
functions and add different test files, so they also apply in either order on
top of each other.

| Order | Bundle                                                      | Fixes                                                                                  | Depends on | Standalone |
| ----- | ----------------------------------------------------------- | -------------------------------------------------------------------------------------- | ---------- | ---------- |
| 1     | `type2-runtime-ignore-termination-signals-during-teardown/` | A `SIGTERM` during the FUSE daemon's teardown leaves a dead mount (`fusefs_main`)      | nothing    | yes        |
| 2     | `type2-runtime-remove-extract-and-run-directory/`           | Extract-and-run never removes its directory with musl (`rm_recursive`, `nftw` limit 0) | nothing    | yes        |

The teardown fix goes first because it is the one our packaging was changed
for (BPP-M2i design D); the cleanup fix was found while verifying it. Neither
PR mentions the other.

Our runtime is built from both: `nix/appimage-runtime.nix` pins
agent-harbor/type2-runtime `54e022d9a6a52f623c66b086e86a8e25e0cc2e6a` (branch
`agent-harbor-runtime`), which is `fedfad5` plus `a5a04ad5d0ee` (the teardown
bundle's commit) plus the cleanup bundle's commit cherry-picked on top of it.
The cleanup commit alone on `fedfad5` is `f7c8a55b505c` (branch
`remove-extract-and-run-directory`). The earlier teardown commit `a7e83f3`
(branch `ignore-termination-signals-during-teardown`) has the same
`runtime.c` change without the test and without a sign-off; it is no longer
pinned, and that branch was deleted on 2026-11-16.

When upstream merges either fix, move the pin to an upstream commit that has
it, drop it from the fork branch we pin, and record the upstream commit in
the bundle's `PR.md` (policy section 7).

## ggml-org/llama.cpp

The llama.cpp patch series for shared prefix caching (`specs/Inference-Node.md`
§ The llama.cpp patch series; approved by Zahary Karadjov, 2026-11-29). Each
bundle is cut on upstream `master`; the node's llama.cpp carries them once it
moves past the base (see each NOTES.md).

Patches 1 and 2 are each standalone on the base but conflict with each other
in `server-slot-sched.{h,cpp}`. The fork branch the node will carry applies 2,
then 1 with the resolution that makes the disk tier honour namespaces; it is
described in `llama.cpp-cache-disk/NOTES.md`, and whichever PR merges second
upstream must carry it. Patch 3 applies on top without a conflict but would
share cells across namespaces; the series adds the namespace check described in
`llama.cpp-cache-share-slots/NOTES.md`.

| Order | Bundle                         | Adds                                                                       | Depends on | Standalone |
| ----- | ------------------------------ | -------------------------------------------------------------------------- | ---------- | ---------- |
| 1     | `llama.cpp-cache-namespace/`   | `cache_namespace`: cached prompts reused only within one namespace         | nothing    | yes        |
| 2     | `llama.cpp-cache-disk/`        | `--cache-disk`: prompt cache states evicted from RAM kept on disk          | nothing    | yes        |
| 3     | `llama.cpp-cache-share-slots/` | `--cache-share-slots`: a slot starts from another slot's prefix (`seq_cp`) | nothing    | yes        |
| 4     | (planned)                      | hybrid models: sharing from context checkpoints                            | 3          | —          |
