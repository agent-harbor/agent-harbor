# DS-097 Trace Summary (tmux startup fallback)

- Scenario ID: DS-097
- Timestamp: 2026-02-09T02-41-47Z
- Context: `ah tui` startup failed when PATH-leading Homebrew tmux (`3.5a`) returned `server exited unexpectedly` on default socket, while nix tmux (`3.6a`) was healthy.

## Baseline Repro

```bash
./target/debug/ah tui --multiplexer tmux
# Error: command failed: tmux new-session -d -s ah -c /Users/georgizlatarev/agent-harbor failed: server exited unexpectedly
```

```bash
/opt/homebrew/bin/tmux list-sessions
# server exited unexpectedly

/nix/store/41wc559ka4dwp9a82j66iswdnjig5hqs-tmux-3.6a/bin/tmux list-sessions
# ah: 16 windows (...)
```

## Fix Validation Loop

1. Added CLI startup selector to probe tmux binaries from PATH and prefer the first healthy candidate.
2. Marked candidates unhealthy when `list-sessions` reports `server exited unexpectedly` on default socket.
3. Added dedicated-socket fallback (`AH_TMUX_SOCKET`) when no healthy default-socket candidate exists but isolated socket probes succeed.
4. Threaded socket fallback through tmux multiplexer startup and attach paths (`-L <socket>`).
5. Added regression tests in `crates/ah-cli/src/tmux_binary.rs`.
6. Rebuilt and re-ran startup smoke launch.

## Automated Verification

```bash
cargo test -p ah-cli --lib tmux_binary::tests::selects_second_candidate_when_first_reports_server_exit_on_default_socket -- --exact --nocapture
cargo test -p ah-cli --lib tmux_binary::tests::selects_second_candidate_when_first_fails_new_session_health_probe -- --exact --nocapture
cargo test -p ah-cli --lib tmux_binary::tests::prepends_selected_tmux_directory_and_preserves_others -- --exact --nocapture
cargo test -p ah-cli --lib tmux_binary::tests::tmux_candidates_from_path_filters_missing_and_non_executable_files -- --exact --nocapture
```

All four tests passed.

```bash
cargo test -p ah-cli --lib tmux_binary::tests -- --nocapture
```

Expanded suite passed (`5 passed; 0 failed`), including dedicated-socket fallback coverage.

## Post-fix Smoke Result

```bash
./target/debug/ah tui --multiplexer tmux
# tmux auto-attach skipped: no usable TTY available
# Run: tmux attach-session -t ah:16
```

Result: startup no longer fails on tmux session creation in this environment.

## Restricted-PATH Repro (Homebrew tmux only)

```bash
env PATH=/opt/homebrew/bin:/usr/bin:/bin /opt/homebrew/bin/tmux list-sessions
# server exited unexpectedly

env PATH=/opt/homebrew/bin:/usr/bin:/bin ./target/debug/ah tui --multiplexer tmux
# tmux auto-attach skipped: no usable TTY available
# Run: tmux -L ah-cli-<pid> attach-session -t ah:1
```

Result: `ah tui` now succeeds even when only the broken default-socket tmux client is on PATH.
