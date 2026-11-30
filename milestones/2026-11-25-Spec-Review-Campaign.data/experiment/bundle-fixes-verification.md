<!-- cspell:disable -->

# Verification of the two `ah bundle` fixes (a5dac6060c, c4392cf410)

Verifier run on nixos-ci-bare-002, 2026-11-26. Fixed build: `origin/agents` at
5fca46c8a7 (both commits are ancestors of it). Unfixed build: `a5dac6060c^`
(bc259eae8e). Both built with `cargo build -p ah-cli --bin ah` (debug) inside
`nix develop`, `CARGO_BUILD_JOBS=4`, `CARGO_TARGET_DIR=~/ah/verify-bundle-target`.
The `platform` submodule directory was empty in the source checkout, so each
worktree got a local `git clone --shared` of `~/ah/spec-review-fixes/platform`
checked out at the pinned `ff3ae0f`. No `ah ask` and no online service was
contacted. Nothing was pushed or committed.

Throwaway fixtures: a git repository with `docs/a.md`, `docs/b.md`,
`sub/deep/x.txt`, a linked worktree of it, a copy named `repo with spaces`, and
a `--config` TOML declaring bundles `ok`, `nopr`, `noinc`, `bogus`, `sp-a-ok`,
`sp-b-bad`, `deep`. Scripts: `~/ah/verify-bundle-exp/{setup,run}.sh` on the host.

## Issue 1: `--repo` ignored, patterns resolved against the working directory

Reproduced before (unfixed build):

```text
$ (cd cwd; ah --repo repo --config cfg.toml bundle ok --out out/ok.md)   exit=0
ok.md = 39 B          # section comments only; "Bundle written" printed
$ (cd repo; ah --config cfg.toml bundle ok --out ok.md)                  exit=0
ok.md = 88 B          # the same bundle from inside the repository root
```

Fixed (same commands): `--repo` from an unrelated directory and from `$HOME`:
exit 0, 88 B, identical to the in-repository run (`PRIMER-A`, `DOC-B` present).
Without `--repo` from `repo/sub/deep`: unfixed 39 B, fixed 88 B (nearest VCS
root used, not the working directory).

## Issue 2: unmatched patterns packed, exit 0

Reproduced before: `ah --config cfg.toml bundle bogus --out bogus.md` inside the
repository: exit 0, "Bundle written", 45 B.

Fixed: exit 1, nothing written, stderr:

```text
Error: refusing to pack: these patterns match no file under .../repo:
  bundle "bogus": also-missing.md, does-not-exist-*.md
```

## Edge cases (fixed build; the unfixed result in brackets)

| Case                                                                                         | Fixed result                                                                                                                                                                                                                                                                                                             |
| -------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `--repo` = subdirectory (`repo/docs`)                                                        | refused, exit 1: that directory is taken as the root, patterns `docs/a.md` match nothing there. This follows the spec literally ("the directory named by `--repo`"). [unfixed: packed 39 B, exit 0]                                                                                                                      |
| `--repo` = linked worktree                                                                   | packed, 88 B, exit 0                                                                                                                                                                                                                                                                                                     |
| relative `--repo repo` (cwd = parent) and `--repo ../repo`                                   | packed, 88 B, exit 0                                                                                                                                                                                                                                                                                                     |
| no `--repo`, cwd `repo/sub/deep`                                                             | packed from the repository root, 88 B [unfixed 39 B]                                                                                                                                                                                                                                                                     |
| no `--repo`, cwd `repo with spaces/sub`                                                      | packed, exit 0                                                                                                                                                                                                                                                                                                           |
| `--repo "<path with spaces>"`                                                                | packed, exit 0                                                                                                                                                                                                                                                                                                           |
| no `--repo`, cwd outside any repository (verified with a `/tmp` dir with no `.git` above it) | exit 1, "the working directory is in no version-control repository ... run it inside a repository or pass `--repo <path>`"; `--list` still exit 0; `--repo` given from there packs. [unfixed: packed an empty bundle, exit 0]                                                                                            |
| primer unmatched, include matches                                                            | refused, exit 1, names `nope.md` only [unfixed: wrote 66 B, exit 0]                                                                                                                                                                                                                                                      |
| include unmatched, primer matches                                                            | refused, exit 1, names `nope-*.md` only [unfixed: wrote 71 B, exit 0]                                                                                                                                                                                                                                                    |
| refusal names every pattern                                                                  | yes: `also-missing.md, does-not-exist-*.md`, grouped per bundle                                                                                                                                                                                                                                                          |
| glob `sp-*` selecting `sp-a-ok` + `sp-b-bad`, `--out-dir`                                    | exit 1, names `sp-b-bad: docs/gone.md`, the good bundle is NOT written (no file in the output directory; for `bogus` with a missing `--out-dir` the directory is not created either). [unfixed: wrote both] The spec is silent on a mixed selection (its sentence is about "a bundle"); the commit chose all-or-nothing. |
| same glob, default output dir                                                                | exit 1, no `.ah/bundles` created                                                                                                                                                                                                                                                                                         |
| refused + `--stdout`                                                                         | exit 1, stdout 0 bytes                                                                                                                                                                                                                                                                                                   |
| refused + `--out` onto an existing file                                                      | exit 1, the pre-existing file is untouched (`PRE`) [unfixed: overwritten]                                                                                                                                                                                                                                                |
| `ok --stdout`                                                                                | exit 0, 88 B on stdout                                                                                                                                                                                                                                                                                                   |
| `--repo` given while cwd is in another repository                                            | `--repo` wins                                                                                                                                                                                                                                                                                                            |
| absolute include pattern                                                                     | still packed                                                                                                                                                                                                                                                                                                             |
| `.agents/config.toml` of `--repo`, no `--config`, cwd elsewhere                              | packs the repository's files                                                                                                                                                                                                                                                                                             |
| nonexistent `--repo`                                                                         | refused, exit 1, but with the message "patterns match no file under <path>" (see defect 4)                                                                                                                                                                                                                               |
| unknown bundle name                                                                          | exit 1 "no bundle matched" (unchanged)                                                                                                                                                                                                                                                                                   |
| `ah spec`                                                                                    | not run (its refinement path launches reviewers). Neither commit touches `spec.rs`, the signature of `unmatched_patterns` is unchanged, and the two `unmatched` tests in the lib suite pass (2 passed). Behaviour not exercised end to end.                                                                              |

## Tests and mutation checks

Cargo tests are blocked by the dev shell hook, so they ran through
`scripts/run-test-suite.sh cargo nextest run -p ah-cli --lib <filter>`.

- `bundle` filter on the fixed tree: 43 tests run, 43 passed (4653 skipped).
- filter `unmatched`: 2 passed.
- `rustfmt --check --edition 2021` on `bundle.rs` and `main.rs`: clean.
- Mutation 1, `repo_root` back to `current_dir()` and `--repo` ignored: 3 failed
  (`bundle_packs_the_files_of_the_repository_named_by_repo`,
  `bundle_with_unmatched_patterns_is_refused_and_writes_nothing`,
  `bundle_without_repo_packs_from_the_nearest_vcs_root`).
- Mutation 2, refusal `bail!` disabled (`if false && ...`): 2 failed
  (`bundle_with_unmatched_patterns_is_refused_and_writes_nothing`,
  `bundle_glob_with_one_unmatched_bundle_writes_no_bundle`).
- Mutation 3, per-bundle check inside the pack loop (late refusal): 1 failed
  (`bundle_glob_with_one_unmatched_bundle_writes_no_bundle`).
- The tree was restored with `git checkout` after each mutation.

## Diff review

- `main.rs`: one line, passes `cli.repo.as_deref()`; nothing unrelated.
- `bundle.rs` comments state intent and cite the spec sentences. `--list`
  returns before repository discovery. Errors are propagated, not swallowed;
  an invalid glob in any selected bundle still aborts with the glob error.
- The refusal is computed over all selected bundles before anything is
  packed or written, which is why mutation 3 is caught.

## Defects found, ranked

1. Medium, same defect class left unfixed: `ah ask --attach-bundle`
   (`crates/ah-cli/src/ask.rs`, around line 296) and `ah research
--attach-bundle` (`research_cmd.rs:689`) still take the repository from
   `std::env::current_dir()` and never call `unmatched_patterns`, so both
   original failures remain there. `specs/CLI/ai-workflow.md` calls
   `--attach-bundle` "equivalent to piping `ah bundle --stdout`". Read from
   source only, not run (it would need `ah ask`).
2. Low-medium: the default output directory is still `.ah/bundles` relative to
   the working directory. Run from `repo/sub/deep` it wrote
   `repo/sub/deep/.ah/bundles/ok.md`, and with `--repo` from an unrelated
   directory it wrote `cwd/.ah/bundles/ok.md`. `specs/CLI/ai-workflow.md` says
   "default: repo bundle cache dir". Not covered by either issue.
3. Low, spec gap: `specs/CLI/ai-workflow.md` § `ah bundle` documents neither
   the repository resolution nor the refusal, nor the all-or-nothing handling
   of a mixed selection. The commits changed no spec.
4. Low: a nonexistent `--repo` path gives "patterns match no file under
   <path>" rather than "repository not found".
5. Low, test fragility: `bundle_without_repo_packs_from_the_nearest_vcs_root`
   panics outside a VCS checkout and asserts on the literal text
   `pub fn unmatched_patterns` inside `bundle.rs`.

## Not verified

- `ah spec` end to end, `ah ask`/`ah research --attach-bundle` behaviour.
- The release build and other platforms; only a debug build on Linux.
- Behaviour with symlinked `--repo`, `.hg`/`.fslckout` roots, or files with
  non-UTF-8 names.
- `nextest list` of the exact 43 test names did not complete (host load average
  above 70); the four new tests are identified by the mutation failures.
- Cleanup: the two worktrees were removed. The target dir, experiment dir and
  scripts remain under `~/ah/verify-bundle-*` on the host.
