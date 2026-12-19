# Windows E2E Test — Remaining Work

## Status Summary

| Area                       | State         | Notes                                                        |
| -------------------------- | ------------- | ------------------------------------------------------------ |
| Sandbox (interpose mode)   | Complete      | M0-M7, 208 tests                                             |
| ACP transport (ah-ipc)     | Complete      | Named pipes on Windows                                       |
| WinFsp host binary         | Complete      | Builds, mounts, control plane works                          |
| WinFsp in DIY toolchain    | Complete      | Auto-installed via env.ps1 sync                              |
| Test filesystem scripts    | Complete      | PowerShell Start-Process + WinFsp bin on PATH                |
| Overlay mode in E2E matrix | Not started   | Detection wired, but no scenarios run overlay on Windows yet |
| NativeTui harness          | Not available | Requires ConPTY integration                                  |
| Electron E2E on Windows    | Not started   | electron-builder configured, tests not ported                |

## Recommended reading

- **Sandbox spec**: `specs/Sandboxing/Local-Sandboxing-on-Windows.md`
- **Test filesystem setup**: `specs/Test-Filesystem.md`
- **E2E test design**: `tests/e2e-tests/acp-client-runs-scenario/ACP-Scenario-Test-Design.md`
- **Windows release status**: `docs/archive/milestone-status/Windows.Release.md`

---

## 1. WinFsp Test Filesystem Launch — DONE

Resolved. Three issues were fixed:

1. **MSYS fork+exec breaks API-set DLL resolution.** Workaround:
   launch via `powershell.exe -Command "Start-Process ..."`.
2. **`winfsp-x64.dll` not on PATH.** Fixed: `env.ps1` adds WinFsp's
   bin directory to PATH.
3. **FsConfig required all JSON fields.** Fixed: added
   `#[serde(default)]` to all `FsConfig` fields in agentharborfs-core.

Verified: `create-test-filesystems.sh` mounts T: with `.agentharborfs/control`,
`cleanup-test-filesystems.sh` kills the process via `taskkill /f /t`.

---

## 2. Overlay Working Copy Mode in E2E Matrix

`TestFilesystemCapabilities::detect()` checks for
`AGENTHARBORFS_FUSE_MOUNT_POINT` and `.agentharborfs/control`, but no E2E scenario
currently exercises `WorkingCopyMode::CowOverlay` on Windows.

### What exists

- `test_filesystem_detection.rs`: detects overlay capability when mount
  point is present (decoupled from daemon socket).
- `sandboxed_matrix_runner.rs` line ~735: sets `temp_base` to the
  AgentHarborFS mount for overlay mode.

### What to do

1. With T: mounted and `AGENTHARBORFS_FUSE_MOUNT_POINT=T:\` set, run the
   E2E matrix and confirm overlay mode appears in detected capabilities.
2. Run at least one ACP scenario with `--working-copy overlay` on
   Windows and validate isolation (writes go to a branch, originals
   untouched).
3. Investigate whether the sandbox interpose shim's path rewriting
   interacts correctly with WinFsp-mounted paths.

### Files

- `tests/e2e-tests/acp-client-runs-scenario/src/test_filesystem_detection.rs`
- `tests/e2e-tests/acp-client-runs-scenario/src/sandboxed_matrix_runner.rs`

---

## 3. NativeTui Harness — ConPTY

The `NativeTui` harness type is gated behind `cfg!(unix)` because it
requires PTY support. Windows has ConPTY
(`CreatePseudoConsole`/`ClosePseudoConsole`) but no integration exists.

### What to do

1. Evaluate whether `conpty` or `windows-rs` ConPTY bindings can
   replace the Unix PTY path.
2. Add `#[cfg(target_os = "windows")]` branch in
   `harness_matrix.rs::HarnessType::is_available()`.
3. Wire ConPTY into the TUI test harness so it can drive the native
   terminal interface on Windows.

### Files

- `tests/e2e-tests/acp-client-runs-scenario/src/harness_matrix.rs`
- Any PTY module in the test harness

---

## 4. Server Event / LocalTask Harness

Four tests in `expected_events.rs` are skipped on Windows:

```rust
if cfg!(windows) {
    ci_skip_tracker::skip!("Server lifecycle and Unix domain sockets not supported on Windows");
}
```

These tests exercise server-side event notification over Unix domain
sockets. `ah-ipc` already provides named-pipe equivalents, but the
event notification layer has not been ported.

### What to do

1. Port the event notification transport to use `ah-ipc` named pipes
   on Windows.
2. Enable the `LocalTask` harness on Windows once event delivery
   works.
3. Remove the `cfg!(windows)` skip in `expected_events.rs`.

### Files

- `tests/e2e-tests/acp-client-runs-scenario/tests/expected_events.rs`
- `crates/ah-ipc/src/lib.rs`

---

## 5. AppContainer Sandbox Mode

AppContainer is implemented (`ah-sandbox-windows` supports it as an
opt-in mode) but compatibility with development tools has not been
validated.

### What to do

1. Test that `cargo`, `node`, `python`, and `git` work correctly
   inside an AppContainer sandbox.
2. Add E2E scenarios that exercise AppContainer restrictions
   (filesystem isolation, network capability filtering).
3. Document which tools require capability grants.

### Files

- `crates/ah-sandbox-windows/src/app_container.rs`
- `specs/Sandboxing/Local-Sandboxing-on-Windows.md` (AppContainer section)

---

## 6. Electron E2E on Windows

`electron-builder.yml` is configured for MSI output (the only Windows
installer), and code
signing is partially wired. No Electron E2E tests run on Windows yet.

### What to do

1. Port the Electron E2E test suite to run on Windows.
2. Validate the MSI install and uninstall flows, per user and per machine.
3. Verify AgentHarborFS WinFsp host is bundled and launched correctly by the
   Electron app on Windows.

### Files

- `electron-app/electron-builder.yml`
- `docs/archive/milestone-status/Windows.Release.md` (W3, W4)

---

## 7. CI Integration

The sandbox test infrastructure has `just` targets (`test-windows-sandbox-smoke`,
`test-windows-sandbox-integration`, `test-windows-sandbox-stress`), but
there is no Windows CI runner executing them automatically.

### What to do

1. Add a Windows runner to CI (GitHub Actions `windows-latest` or
   self-hosted ARM64).
2. Run sandbox smoke + integration tests on every PR.
3. Run WinFsp overlay E2E tests if WinFsp can be installed in CI
   (the MSI supports `/qn` silent install).

---

## Priority Order

1. **WinFsp launch fix** — unblocks everything else (section 1)
2. **Overlay mode validation** — proves the cow-overlay pipeline works
   end-to-end on Windows (section 2)
3. **CI integration** — prevents regressions (section 7)
4. **Event notification port** — unlocks LocalTask harness (section 4)
5. **ConPTY / NativeTui** — unlocks full TUI testing (section 3)
6. **AppContainer validation** — hardening (section 5)
7. **Electron E2E** — packaging milestone (section 6)
