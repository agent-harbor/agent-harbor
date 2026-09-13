# `ah-sandbox-windows-e2e-tests` — helper-based mechanics tests

These tests exercise low-level Detours / Job Object mechanics via the
test-only `inject::*` helpers (`inject::launch_with_dll(...)` in
particular). They are **necessary but NOT sufficient**: any change to
the CLI sandbox path must ALSO be exercised by a CLI-level integration
test in `crates/ah-cli/tests/sandbox_workspace_agentharborfs_windows.rs` (on
Windows) or `crates/ah-cli/tests/sandbox_workspace_agentharborfs.rs` (on
Unix).

## Why two layers of tests?

The helpers here construct a Detours-injected child process directly,
bypassing every layer of the real CLI: argument parsing, config
resolution, provider selection, the `ah-sandbox-windows` Job-Object
wrapper, the AgentHarborFS-mount-discovery path, etc. That makes them ideal
for pinning individual hook behaviors and the low-level injection
mechanics — but it also means they CANNOT catch regressions in the
glue code that sits between `ah agent sandbox` and the injected
process.

Prior to 2026-05, the only Windows sandbox tests in the repo were the
helper-based ones in this directory. The CLI-level
`ah agent sandbox --fs-snapshots agentharborfs-interpose ...` path had **zero**
test coverage. As a result, a regression shipped in which the CLI's
Windows branch called `run_in_job_object()` (no DLL injection) instead
of a DLL-injecting variant, so every interpose-mode sandbox spawned an
un-hooked child that wrote straight to host NTFS. The helper-based
tests in this directory all passed because they injected the DLL
themselves; nothing tested the real CLI path.

The fix introduced `run_in_job_object_with_dlls` and wired the AgentHarborFS
interpose shim into the CLI's Windows branch. The CLI-level integration
tests in `crates/ah-cli/tests/sandbox_workspace_agentharborfs_windows.rs` pin
that behavior with end-to-end assertions on host filesystem state after
the sandbox exits.

## Adding new tests

When adding a test in this directory that uses
`inject::launch_with_dll(...)` to assert a **filesystem-isolation**
property (write doesn't leak, read returns overlay content, etc.), you
must ALSO add a CLI-level counterpart in
`crates/ah-cli/tests/sandbox_workspace_agentharborfs_windows.rs` that asserts
the same property end-to-end through `ah agent sandbox`.

The meta-test
`e2e_cli_level_coverage_exists_for_each_inject_helper_test`
(in `sandbox_workspace_agentharborfs_windows.rs`) enforces this: it scans
this directory for `inject::launch_with_dll` callers and verifies each
caller has either a CLI counterpart mapping in
`FS_ISOLATION_INJECT_TESTS` or an explicit out-of-scope entry in
`NON_FS_ISOLATION_INJECT_TESTS`.

Tests that exercise non-filesystem mechanics (process enumeration,
network policy, resource limits, approval flow, packaging contract) do
NOT require a CLI counterpart for the
Windows-Interpose-Parity initiative — list them in
`NON_FS_ISOLATION_INJECT_TESTS` to satisfy the meta-test.
