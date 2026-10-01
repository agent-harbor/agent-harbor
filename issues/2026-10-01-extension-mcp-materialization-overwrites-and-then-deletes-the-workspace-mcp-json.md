# Materializing an Extension's MCP servers for Claude rewrites the workspace's own `.mcp.json`, and teardown deletes it

| | |
|---|---|
| Status | open |
| Recorded | 2026-10-01 |
| Observed in | agent-harbor @ 2338c1ca (`agents`) |
| Area | `crates/ah-agents/src/extras_translate.rs` (`materialize`, `teardown`, `mcp_config_target`); `crates/ah-agents/src/mcp_config.rs` (`merge_and_write_mcp_config`); `crates/ah-cli/src/agent/start.rs` (the launch root) |

## Observed

At launch, `start.rs` materializes the effective Extension set with
`root = config.working_dir`, which is the agent's workspace.

For Claude, `mcp_config_target` resolves the MCP file to
`root.join(".mcp.json")`. That is the repository's own project-scope MCP file.

`materialize` writes it through `merge_and_write_mcp_config`, which:

- reads an existing `.mcp.json` if there is one. A file that fails to parse is
  replaced with an empty config (`unwrap_or_else(|_| McpServersConfig { .. })`);
- inserts the Extension's servers;
- rewrites the whole file with `serde_json::to_string_pretty`.

`teardown` then removes that path outright if it exists:

```rust
if let Some(McpConfigTarget { path, .. }) = mcp_config_target(outcome.agent, root) {
    if path.exists() {
        remove_file(&path)?;
```

It records nothing about whether the file existed before materialization.

In a repository that tracks a `.mcp.json` (agent-harbor itself does:
`git ls-files .mcp.json`), a session that enables any MCP-bearing Extension
therefore:

1. rewrites the tracked file while the agent runs. The session diff shows the
   Extension's servers plus the re-serialization of every existing entry, and
   that change can be committed with the agent's work;
2. deletes the tracked file at teardown, together with the user's own servers.
   A file that did not parse is lost at step 1.

In a repository that does not track `.mcp.json`, the file is an untracked
artifact in the workspace for the whole session, so it shows up in any diff
or commit that includes untracked files.

The Cursor (`.cursor/mcp.json`), Codex (`.codex/config.toml`) and Antigravity
(`.gemini/config/mcp_config.json`) targets use the same pattern. The Codex
target is written with `codex_config_toml`, which does not merge at all.

## Expected

- `milestones/Extras.milestones.org`, EX2 deliverable "Idempotent materialize
  + teardown" (marked done): "`teardown` removes exactly what was
  materialized". The EX4a verification lists
  `test_launch_materialize_then_teardown_leaves_clean_tree`. A pre-existing
  `.mcp.json` was not materialized, so teardown must not remove it, and the
  tree after teardown must equal the tree before materialization.
- `specs/Extensions.md`, "Per-Agent Translation", places Claude's MCP piece as
  a "`.mcp.json` entry". That is an entry in the file, not ownership of the
  file.
- Not specified. Proposed: whether materialized artifacts may appear in the
  session's diff at all. No spec says so either way.

## Evidence

Inferred from code, not reproduced. No agent session was run.

The existing tests start from a temp root with no `.mcp.json`. That includes
`extras_launch.rs`'s teardown test, which asserts
`!root.join(".mcp.json").exists()` after teardown. Those tests cannot see
this.

To reproduce: in a git repository with a committed `.mcp.json` holding one
server, run `ah agent start` (Claude) with an Extension that declares an MCP
server. During the session, `git diff -- .mcp.json` is non-empty. After the
session ends, `git status` reports `deleted: .mcp.json`.

## Suggested direction

There are two options:

- Snapshot the target before writing. On teardown, restore the original
  bytes, or remove only the entries that were inserted. This keeps the
  repo-root location Claude reads, at the cost of a restore path that has to
  survive a crash. The RAII guard does not run on SIGKILL.
- Materialize into a location outside the workspace and point the agent at
  it. Claude Code accepts `--mcp-config <file>`, and the others have
  equivalent flags or env. Then nothing enters the workspace or its diff. The
  cost is a per-agent launch flag in place of a file convention, and agents
  without such a flag would have none.

## Related

- `milestones/Extras.milestones.org`, EX2 and EX4a.
- `specs/Extensions.md`, "Migrating the Figma setup off a plaintext
  `.mcp.json`". That section describes the repo-root `.mcp.json` that this
  teardown would delete.
- Archive search: `git log --all -i -S'mcp.json' -- issues/` found nothing.
