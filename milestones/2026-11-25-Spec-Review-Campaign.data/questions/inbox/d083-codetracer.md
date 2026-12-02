<!-- cspell:ignore CPATH Solana -->

# Questions for the operator, batch d083 (codetracer-specs)

## Q1 (finding 0): does the Solana declared-Nim trust boundary cover untracked inputs?

`spec/Testing/Solana-Declared-Nim-Environment-Trust.md` binds "complete tracked Git tree/index ... plus exact tracked regular .envrc". The locked Nim `.envrc` also sources `../direnv-nix-flake-overrides/plugin/flake-overrides.bash`, an untracked `.env` (`dotenv_if_exists`) and sibling flake overrides (`NIX_FLAKE_OVERRIDE_AUTO=1`), none verified; `build-decoder` runs `direnv exec` later with no re-check.
Options: (a) CI disables auto overrides and requires `.env` and the sibling plugin absent, refusing otherwise; (b) the spec states that the guarantee covers tracked bytes only. Recommended: (a). Draft: "Before `direnv allow`, refuse when `.env` or `../direnv-nix-flake-overrides` exists, and run with `NIX_FLAKE_OVERRIDE_AUTO=0`; repeat the tracked-tree check immediately before every later `direnv exec`."

## Q2 (finding 4): census freshness for the runner-selector inventory

The census (`tools/runner-fleet-census.json`) carries no acquisition time or revision. Options: a freshness limit (e.g. 14 days) that fails CI, or one that only warns (CI cannot refresh the census itself). Recommended: record the time and revision in the generated header and warn past 14 days.

## Q3 (finding 5): two concurrent Repro runs with different compilers in one checkout

`ci/lib/repro-cargo-slot.sh` retires `active` by rename with no lock or in-use check. Options: (a) refuse to retire while any `.cargo-lock` in `active` is held, with a named error; (b) a lock held from slot bind through the Cargo actions (needs engine support); (c) per-compiler target paths (needs a run-time target directory in Reprobuild). Recommended: (a) now, (c) as the plan. Draft for `UI-Cargo-Output-Ownership.md` § The slot: "The slot step refuses to retire `active` while any Cargo lock inside it is held, naming the holder's lock file."

## Q4 (finding 7): hermetic header search for native C profiles

`Trace-Format-Declared-Native-C-Profiles.md` keeps an inherited CPATH suffix; GCC searches it before its own headers (decoy measured); the workflow now passes `--passC:-I...` and no CPATH. Options: refuse/clear inherited CPATH for the compiler step, or accept operator include dirs on self-hosted runners. Recommended: clear it for the compiler step, and rewrite the section to the `--passC -I` mechanism.

## Q5 (finding 11): approval of the implemented trace-writer producer interface

`Trace-Writer-Shared-Library-Producer.md` and its amendment are "Proposed — no named human approval recorded" while implemented in trace-format-nim `5802203` (dev) and `e606c36` (agents only). Only the owner can approve or keep it proposed.

## Q6 (finding 22): may finalized database ingestion publish a result incomplete only through forward-compatible tag skips?

`rust-checked-finalized-reader-seam.md` forbids "partial-success database publication" yet preserves skipping unknown tags >= 10 with a diagnostic (`trace-events.md` § Forward Compatibility). Recommended: define partial success as a decode error; default ingestion publishes a skip-only incomplete result with the diagnostic and records the status; a lossless mode refuses it.
