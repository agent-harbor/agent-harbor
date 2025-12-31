# TUI Linux Handoff (tmux workflow)

Context:

- Branch: `tui-linux-dashboard`
- Latest commit: `cdc650ef` (tmux task workflow improvements + dashboard launch command line)
- Tests: `just test-rust` green on this branch

What was changed recently:

- tmux dashboard auto-attach already in place; added `F1` binding to jump back to dashboard (`crates/ah-cli/src/tui.rs`).
- Task panes are now agent-only (no editor shell pane); multi-agent launches split into panes in a single task window (`crates/ah-core/src/local_task_manager.rs`, `crates/ah-tui-multiplexer/src/lib.rs`).
- Dashboard task cards show a `Launch:` line with the exact command used (`crates/ah-tui/src/view/dashboard_view.rs` + launch command plumbing in core).
- Default launch options now prefer non-interactive output; dedupe `--non-interactive` flags (`crates/ah-tui/src/view_model/*`, `crates/ah-core/src/agent_executor.rs`).
- Codex `--rollout-hook` is gated by help detection to avoid CLI failures (`crates/ah-agents/src/codex.rs`).

Current blocker:

- On Linux, creating a new task from the dashboard can error with:
  "Failed to spawn agent process (os error 2)"
  "no such file or directory (os error 2)"
- This happens after the recent mux/layout and non-interactive changes; tmux panes open but the agent does not start.

Repro:

1. `cargo build -p ah-cli`
2. `./target/debug/ah tui --multiplexer tmux`
3. Create a task from the dashboard (e.g., Codex). Observe spawn error in the task output.

Debug tips:

- The dashboard now prints the exact `Launch:` command per task card. Use it to sanity-check.
- Compare PATH in tmux panes vs. shell; `codex`/`claude` binaries might be missing in tmux.
- Check whether the failing binary is `codex`/`codex-acp` or the wrapper `ah agent record` and whether the `--` separator is correct.

Files to focus:

- `crates/ah-core/src/local_task_manager.rs` (layout + split behavior, agent command)
- `crates/ah-core/src/agent_executor.rs` (command assembly + non-interactive flags)
- `crates/ah-tui-multiplexer/src/lib.rs` (agent-only layout, tilix path)
- `crates/ah-cli/src/tui.rs` (tmux dashboard shortcut binding)
- `crates/ah-tui/src/view/dashboard_view.rs` (launch command display)

Next steps:

- Confirm which binary is missing (use Launch line + `which <binary>` inside tmux).
- If PATH mismatch is confirmed, decide whether to inject PATH into tmux panes or surface a clearer error in the dashboard.
- If the command is malformed, adjust `AgentExecutor::get_agent_command_with_options` or mux `split_pane`/`run_command` invocation.
