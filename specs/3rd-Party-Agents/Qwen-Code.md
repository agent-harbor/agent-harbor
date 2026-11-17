# Qwen Code — Integration Notes

> Usually this information can be obtained by checking out command-line help screens or man pages for the agent software.

## Overview

Qwen Code is Alibaba's coding agent CLI, invoked as `qwen`. It began as a
fork of the Gemini CLI and has since replaced the Gemini CLI's session
subsystem with its own. Agent Harbor's SSH remote-session integration and the
measured LLM wire format are in
[Qwen-Recording-Notes.md](Qwen-Recording-Notes.md).

- **GitHub**: <https://github.com/QwenLM/qwen-code>
- **Version**: 0.23.4 (the Agent Harbor dev shell, 2026-11-14)

### Session continuation (conversation resume)

`qwen --help` of 0.23.4 states the resume options (measured 2026-11-14):

```text
  -c, --continue        Resume the most recent session for the current project.
  -r, --resume          Resume a specific session by its ID. Use without an ID to show session picker.
      --session-id      Specify a session ID for this run.
      --fork-session    Create a new forked session from the resumed session. Must be used with --resume or --continue.
```

- **Resume by id**: `qwen -r <id>` continues that session. `-r` and
  `--resume` are one option (a short alias and its long name), so
  `qwen --resume <id>` is the same command. Agent Harbor spells it `-r <id>`:
  the session forker (`crates/ah-core/src/session_forker.rs`) and the Qwen
  Code entry of the recovery capability registry
  (`crates/ah-recovery-capability`) both use that spelling.
- **Without an id**: `-r` opens a session picker, so a resume always names the
  id.
- **The id**: the session's UUID, the stem of its file in the project's chats
  directory (below). The session is found by scanning that directory, so it
  must be resumed from the same working directory it was written for.
- **Proof**: the native resume history matrix
  (`test_session_supervision_native_resume_history_matrix`,
  `tests/e2e-tests/acp-client-runs-scenario/tests/resume_from_ahr_matrix.rs`)
  imports an Agent Harbor recording into qwen 0.23.4's store through the
  production `ah session resume-ahr`, resumes the exact id with `qwen -r <id>`
  against a mocked LLM, and requires its first request to carry the recorded
  history.

### Where are chat sessions stored?

`~/.qwen/projects/<sanitize(cwd)>/chats/<sessionId>.jsonl`, where
`sanitize(cwd)` replaces every non-alphanumeric character of the working
directory with `-`. The format is a `parentUuid`-chained JSONL record log; the
production writer is `crates/ah-agents/src/qwen_session/`, whose module
documentation records the record types and how they were measured.

### Compaction

No source available to Agent Harbor states whether or when Qwen Code compacts
a session's history by itself.
