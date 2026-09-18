# AH CLI: Code Generation (ah code)

[← Back to CLI Overview](README.md)

---

### 21) Code (`ah code`)

```text
ah code [PROMPT] [OPTIONS] [-- AGENT_ARGS...]

DESCRIPTION
  Launch a coding/implementation agent. Like the direct agent launchers but
  with an explicit --agent flag (defaulting to Claude) and task executor set
  to native mode.

ARGUMENTS
  PROMPT              Task prompt

OPTIONS
  --agent <TYPE>      Agent software to use (default: claude)
  (All common options from section 20 apply)

EXAMPLES
  ah code "Implement the REST endpoint for user creation"
  ah code --agent codex "Fix the build" --non-interactive
```



---
[← Back to CLI Overview](README.md)
