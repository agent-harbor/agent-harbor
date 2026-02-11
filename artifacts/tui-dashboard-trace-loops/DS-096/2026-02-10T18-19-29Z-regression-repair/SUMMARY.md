# DS-096 Trace Loop Summary (2026-02-10)

## Scenario

Live dashboard `scenario_render` tests produce stable full-frame snapshots in fail-fast loops.

## Loop Evidence

1. Reproduced regression in isolated-target fail-fast run:
   - `just test-rust-package ah-tui --test scenario_render --run-ignored all`
   - Failure: `ENOENT` while spawning CLI binary.
2. Assessed root cause:
   - Test derived `ah` path from `current_exe()` by parent traversal.
   - With `CARGO_TARGET_DIR=/tmp/...`, traversal resolved to `/tmp/target/debug/ah` instead of workspace binary.
3. Mutated/fuzzed path resolution:
   - Added `resolve_ah_cli_binary()` with ordered fallbacks:
     - `AH_CLI_BINARY`
     - `CARGO_BIN_EXE_ah`
     - workspace `target/debug/ah` via `CARGO_MANIFEST_DIR`
     - `CARGO_TARGET_DIR/debug/ah`
     - PATH lookup
4. Re-ran isolated gate:
   - `just test-rust-package ah-tui --test scenario_render --run-ignored all`
   - Result: pass (`3/3`).
5. Re-ran one-go dashboard sweep including scenario_render:
   - Result: pass.

## Outcome

Scenario remains `AUTO-PASS`; snapshot tests are now stable across isolated target-dir runs used in fail-fast loops.
