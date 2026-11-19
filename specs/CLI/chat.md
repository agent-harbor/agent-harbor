# AH CLI: Cloud LLM Chat and Agent

[← Back to CLI Overview](README.md)

---

## 9b) Cloud LLM Chat & Agent (`ah chat`, `ah cloud-agent`)

Commands for interactive chat sessions and cloud LLM agent integration using
the browser automation infrastructure.

### ah chat

```text
ah chat [OPTIONS]

SYNOPSIS
  ah chat
  ah chat --service claude
  ah chat --service chatgpt --model gpt-4o

DESCRIPTION
  Launch an interactive chat session with a cloud LLM service using the
  Agent Activity UI. The cloud LLM (Claude, ChatGPT, Gemini, Grok) is
  accessed through the browser automation infrastructure and wrapped as
  an ACP agent, allowing it to be paired with the standard Agent Activity
  UI for a rich interactive experience.

  This is equivalent to launching a cloud LLM as an ACP agent and then
  connecting the Agent Activity UI to it. The session appears in the
  task feed and supports all standard Agent Harbor features: event
  streaming, session recording, and workspace integration.

OPTIONS
  --service <SERVICE>        Cloud service (chatgpt, claude, gemini, grok)
                             Default: first service with authenticated profile
  --model <MODEL>            Request specific model (service-dependent)
  --browser-profile <NAME>   Browser profile for auth
  --workspace <PATH>         Workspace root (default: current directory)

CONFIGURATION
  [chat]
  service-preference = ["claude", "chatgpt", "gemini", "grok"]
  browser-profile = "default"
```

```bash
# Interactive chat with Claude
ah chat --service claude

# Chat with ChatGPT using a specific model
ah chat --service chatgpt --model gpt-4o
```

☐ Proposed (operator, 2026-11-18): a message typed into the WebUI's or the TUI's
new-conversation input can become a web chat without naming `ah chat`: the
conversation-kind router sends it to web chat or to a Manager conversation, and
trigger words force either
([External-Conversation-Routing.md → The conversation-kind router](../External-Conversation-Routing.md#the-conversation-kind-router)).
A web chat started that way runs as `ah chat` does, with the services the
message's sigil names or the `[chat]` defaults.

### ah cloud-agent

```text
ah cloud-agent [OPTIONS]

SYNOPSIS
  ah cloud-agent --service claude
  ah cloud-agent --service chatgpt --harness coding
  ah cloud-agent --service gemini --harness delegating

DESCRIPTION
  Launch a cloud LLM service as an ACP-compatible agent. The cloud LLM is
  accessed through the browser automation infrastructure and exposed as an
  ACP server over stdio. This allows any ACP client (TUI, WebUI, other
  harnesses) to interact with the cloud LLM as if it were a local agent.

  Three harness modes are available:

  - coding:      The LLM generates JavaScript code calling h.run(), h.read(),
                 h.write(), h.done() to solve coding tasks directly.
  - delegating:  The LLM generates JavaScript code calling d.spawnAgent(),
                 d.waitForAgent() to coordinate multiple sub-agents.
  - manager:     The LLM generates JavaScript code calling m.createSession(),
                 m.subscribeToSession() to orchestrate long-horizon tasks.
  - chat:        Plain ACP chat mode (no harness, just message exchange).

  The agent communicates via ACP JSON-RPC 2.0 over stdio, making it
  composable with all Agent Harbor infrastructure.

OPTIONS
  --service <SERVICE>        Cloud service (chatgpt, claude, gemini, grok)
                             Default: first service with authenticated profile
  --harness <MODE>           Harness mode: coding, delegating, manager, chat
                             Default: chat
  --model <MODEL>            Request specific model
  --browser-profile <NAME>   Browser profile for auth
  --workspace <PATH>         Workspace root (default: current directory)
  --task <TEXT>               Task description (required for coding/delegating/manager)
  --task-file <FILE>         Read task from file
  --max-turns <N>            Maximum agent loop turns (default: 50)

CONFIGURATION
  [cloud-agent]
  service-preference = ["claude", "chatgpt", "gemini", "grok"]
  default-harness = "chat"
  browser-profile = "default"
  max-turns = 50
```

```bash
# Launch Claude as an ACP chat agent
ah cloud-agent --service claude

# Launch ChatGPT as a coding agent for a task
ah cloud-agent --service chatgpt --harness coding --task "Fix the auth bug"

# Launch Gemini as a delegating agent
ah cloud-agent --service gemini --harness delegating --task-file task.md

# Use as an ACP server for other tools
ah cloud-agent --service claude | ah acp --stdin
```

---

[← Back to CLI Overview](README.md)
