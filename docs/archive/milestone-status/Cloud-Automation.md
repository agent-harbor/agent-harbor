### Overview

This historical record preserves the original execution plan and results. See [Cloud Sessions](../../../milestones/2026-11-19-Cloud-Sessions.milestones.org) LEGACY-M10 for current adapter work and the [adapter inventory](adapters.md) for evidence.

**Goal**: Deliver production-ready cloud agent execution support with Playwright-driven browser automation workers, real-time streaming, provider-specific adapters, and seamless integration with agent browser profiles for authenticated cloud platform access.

**Extended Goal**: Enable browser automation for AI chat interfaces (ChatGPT, Claude, Gemini, Grok) to support research workflows in [Long-Horizon Task Execution](../../../specs/Long-Horizon-Task-Execution.md), including external research via `chatgpt_deep_research` and similar targets.

**Approach**: Build reusable Rust components for browser automation and provider adapters with custom streaming. Integrate with the existing agent browser profiles system for seamless authentication. Execute in phases with parallelizable tracks for different cloud providers. Each milestone is designed to be independently testable with fully automated tests that do not require external network access.

**Testing Strategy**: Before targeting live provider UIs, we stand up lightweight mock websites that mirror the required DOM flows. Playwright runs against these mock sites in CI to validate navigation, submission, streaming, and adapter decoding deterministically (no external network, no third-party drift). Once stable, the same flows are exercised against real providers with feature flags. Mock site assets live in `tests/tools/mock-cloud-agent-service`.

**Current Status**: ✅ M0 complete (including M0.1, M0.2, M0.E). ✅ M1 complete. ✅ All chat service adapters complete (ChatGPT, Claude, Gemini, Grok, DeepSeek, Kimi, chat.z.ai). ✅ Chat export utility complete with Maildir architecture, parallel workers, incremental sync, file attachments, Canvas/Artifacts, thoughts/sources, and message threading. ✅ Live integration tests complete for all chat services (ChatGPT, Claude, Gemini, Grok, DeepSeek, Kimi, chat.z.ai). ✅ Coding agent adapters complete for Jules (M2.C3) and Cursor (M2.C5). ✅ CLI integration complete (M3). 🚧 Remaining coding agents pending (M2.C1, M2.C2, M2.C4). 🚧 Hardening pending (M4).

**Last Updated**: 2026-01-26

---

### Target Services

This infrastructure supports automation of two categories of AI services:

#### Chat Services (for research workflows)

Used by the research agent in [Long-Horizon Task Execution](../../../specs/Long-Horizon-Task-Execution.md) for external AI queries.

| Service           | Domain            | Historical design                                                                                        |
| ----------------- | ----------------- | -------------------------------------------------------------------------------------------------- |
| **ChatGPT**       | chatgpt.com       | [ChatGPT.design.md](../../../electron-app/src/main/browser-automation/adapters/docs/ChatGPT.design.md)   |
| **Claude.ai**     | claude.ai         | [Claude.design.md](../../../electron-app/src/main/browser-automation/adapters/docs/Claude.design.md)     |
| **Google Gemini** | gemini.google.com | [Gemini.design.md](../../../electron-app/src/main/browser-automation/adapters/docs/Gemini.design.md)     |
| **xAI Grok**      | grok.com          | [Grok.design.md](../../../electron-app/src/main/browser-automation/adapters/docs/Grok.design.md)         |
| **DeepSeek**      | chat.deepseek.com | [DeepSeek.design.md](../../../electron-app/src/main/browser-automation/adapters/docs/DeepSeek.design.md) |
| **Kimi**          | kimi.moonshot.cn  | [Kimi.design.md](../../../electron-app/src/main/browser-automation/adapters/docs/Kimi.design.md)         |
| **chat.z.ai**     | chat.z.ai         | [ChatZAI.design.md](../../../electron-app/src/main/browser-automation/adapters/docs/ChatZAI.design.md)   |

#### Coding Agents (for task execution)

Cloud-based coding agents that execute software development tasks autonomously.

| Service                 | Domain             | Status File                                                            |
| ----------------------- | ------------------ | ---------------------------------------------------------------------- |
| **OpenAI Codex**        | chatgpt.com/codex  | [Codex.status.md](Cloud-Providers/Codex.md)                     |
| **Claude Code for Web** | claude.ai/code     | [Claude-Code-Web.status.md](Cloud-Providers/Claude-Code-Web.md) |
| **Google Jules**        | jules.google       | [Jules.status.md](Cloud-Providers/Jules.md)                     |
| **GitHub Copilot**      | github.com/copilot | [Copilot.status.md](Cloud-Providers/Copilot.md)                 |
| **Cursor Web**          | cursor.com/agents  | [Cursor.status.md](Cloud-Providers/Cursor.md)                   |

Each service has its own status file tracking service-specific implementation details. This document tracks the shared infrastructure.

---

### Component Architecture

```
┌─────────────────────────────────────────────────────────────────────────────┐
│                              CLI Layer (ah)                                  │
│  ah task --agent cloud-codex    ah agent follow-cloud-task <ID>             │
│  ah agent ask-expert            ah chat --service chatgpt                   │
└─────────────────────────────────────────────────────────────────────────────┘
                                      │
                                      ▼
┌─────────────────────────────────────────────────────────────────────────────┐
│                         cloud-worker (Rust binary)                           │
│  Thin binary bridging CLI ↔ Electron TypeScript automation via NDJSON       │
└─────────────────────────────────────────────────────────────────────────────┘
                                      │
              ┌───────────────────────┼───────────────────────┐
              ▼                       ▼                       ▼
┌─────────────────────┐  ┌─────────────────────┐  ┌─────────────────────┐
│ cloud-automation-   │  │ agent-browser-      │  │ Electron Automation │
│ core (Rust)         │  │ profiles (Rust)     │  │ Host (TypeScript)   │
│ (session mgmt)      │  │ (profile discovery) │  │ (Playwright engine) │
└─────────────────────┘  └─────────────────────┘  └─────────────────────┘
                                                            │
                                                            ▼
                              ┌─────────────────────────────────────────────┐
                              │        Chat Service Adapters (TypeScript)   │
                              │  ChatGPT │ Claude │ Gemini │ Grok │ ...     │
                              └─────────────────────────────────────────────┘
                                                            │
                                                            ▼
┌─────────────────────────────────────────────────────────────────────────────┐
│                    Electron Automation Shell (BrowserWindow)                 │
│  Hidden webview with profile-bound userData, IPC visibility control         │
└─────────────────────────────────────────────────────────────────────────────┘
```

**Crates:**

- `crates/agent-browser-profiles`: Profile discovery per [Agent-Browser-Profiles.md](../../../specs/Agent-Browsers/Agent-Browser-Profiles.md)
- `crates/cloud-automation-core`: Playwright engine, session management, auth persistence
- `bins/cloud-worker`: Rust binary bridging automation events to NDJSON streaming

**Electron App (TypeScript):**

- `electron-app/src/main/browser-automation/automation-shell.ts`: Hidden automation window
- `electron-app/src/main/browser-automation/playwright-manager.ts`: Electron-focused Playwright launcher
- `electron-app/src/main/browser-automation/adapters/`: Per-service chat adapters (TypeScript)
  - `base/`: `ChatServiceAdapter` abstract class and shared interfaces
  - `chatgpt/`: ChatGPT adapter implementation
  - `claude/`: Claude.ai adapter implementation
  - `gemini/`: Gemini adapter implementation
  - `grok/`: Grok adapter implementation
  - `docs/`: Design documents for each adapter

---

### Milestone Structure (Incremental & Testable)

Each milestone is designed so that:

1. All tests pass with `just test-rust` before and after the milestone
2. Tests do not require external network access (use mocks)
3. Each milestone delivers independently valuable functionality
4. No milestone introduces regressions in the larger test suite

#### Phase 0: Foundation (Infrastructure)

| Milestone | Status      | Description                                     |
| --------- | ----------- | ----------------------------------------------- |
| M0        | ✅ Complete | Agent browser profiles crate                    |
| M0.MCP    | ✅ Complete | MCP server evaluation and setup                 |
| M0.L      | ✅ Complete | Manual login setup (user action required)       |
| M0.V      | ✅ Complete | Login verification with non-destructive actions |
| M0.1      | ✅ Complete | Generic chat interface abstraction              |
| M0.2      | ✅ Complete | Mock chat service for testing                   |
| M0.E      | ✅ Complete | Electron host RPC integration                   |

#### Phase 1: Core Automation Engine

| Milestone | Status      | Description             |
| --------- | ----------- | ----------------------- |
| M1        | ✅ Complete | Browser automation core |
| M1.5      | ✅ Complete | Mock provider website   |

#### Phase 2: Chat Service Adapters

> **Note**: There are two parallel implementation efforts for chat service adapters:
>
> 1. **Historical TypeScript report** (electron-app). See [Cloud Sessions](../../../milestones/2026-11-19-Cloud-Sessions.milestones.org) (LEGACY-M10) for outstanding work and live verification.
> 2. **Rust Design** (crates/cloud-providers): 🚧 Pending - Design documents for future Rust implementation

**TypeScript Implementation** - `electron-app/src/main/browser-automation/adapters/docs/`:

- [ChatServiceAdapter.design.md](../../../electron-app/src/main/browser-automation/adapters/docs/ChatServiceAdapter.design.md) - Shared interfaces and abstract base class
- [ChatGPT.design.md](../../../electron-app/src/main/browser-automation/adapters/docs/ChatGPT.design.md) - ChatGPT implementation
- [Claude.design.md](../../../electron-app/src/main/browser-automation/adapters/docs/Claude.design.md) - Claude.ai implementation
- [Gemini.design.md](../../../electron-app/src/main/browser-automation/adapters/docs/Gemini.design.md) - Gemini implementation
- [Grok.design.md](../../../electron-app/src/main/browser-automation/adapters/docs/Grok.design.md) - Grok implementation

**Rust Design Documents** - `crates/cloud-providers/docs/`:

- [ChatInterface-Design.md](../../../crates/cloud-providers/docs/ChatInterface-Design.md) - Core trait design
- [ChatGPT-Adapter.md](../../../crates/cloud-providers/docs/ChatGPT-Adapter.md) - ChatGPT implementation spec
- [Claude-Adapter.md](../../../crates/cloud-providers/docs/Claude-Adapter.md) - Claude.ai implementation spec
- [Gemini-Adapter.md](../../../crates/cloud-providers/docs/Gemini-Adapter.md) - Gemini implementation spec
- [Grok-Adapter.md](../../../crates/cloud-providers/docs/Grok-Adapter.md) - Grok implementation spec

Each adapter has incremental milestones with automated tests. See design documents for details.

**ChatGPT Adapter (M2.0.x)**

| Milestone    | Status      | Description                    | Test                              |
| ------------ | ----------- | ------------------------------ | --------------------------------- |
| M-ChatGPT-0  | ✅ Complete | Login verification             | `test_chatgpt_login_verification` |
| M-ChatGPT-1  | ✅ Complete | Chat history listing           | `test_chatgpt_list_chats`         |
| M-ChatGPT-2  | ✅ Complete | Load chat messages             | `test_chatgpt_load_chat_messages` |
| M-ChatGPT-3  | ✅ Complete | New chat creation              | `test_chatgpt_new_chat`           |
| M-ChatGPT-4  | ✅ Complete | Prompt submission (non-stream) | `test_chatgpt_submit_prompt`      |
| M-ChatGPT-5  | ✅ Complete | Streaming observation          | `test_chatgpt_streaming`          |
| M-ChatGPT-6  | ✅ Complete | Model selection                | `test_chatgpt_model_selection`    |
| M-ChatGPT-7  | ✅ Complete | Web search toggle              | `test_chatgpt_web_search`         |
| M-ChatGPT-8  | ✅ Complete | Agent mode (Plus/Pro)          | `test_chatgpt_agent_mode`         |
| M-ChatGPT-9  | ✅ Complete | Deep research (Plus/Pro)       | `test_chatgpt_deep_research`      |
| M-ChatGPT-10 | ✅ Complete | Chat export                    | `test_chatgpt_export_trigger`     |

**Claude.ai Adapter (M2.1.x)**

| Milestone   | Status      | Description                 | Test                             |
| ----------- | ----------- | --------------------------- | -------------------------------- |
| M-Claude-0  | ✅ Complete | Login verification          | `test_claude_login_verification` |
| M-Claude-1  | ✅ Complete | Chat history listing        | `test_claude_list_chats`         |
| M-Claude-2  | ✅ Complete | Load chat messages          | `test_claude_load_chat_messages` |
| M-Claude-3  | ✅ Complete | New chat creation           | `test_claude_new_chat`           |
| M-Claude-4  | ✅ Complete | Prompt submission           | `test_claude_submit_prompt`      |
| M-Claude-5  | ✅ Complete | Streaming observation       | `test_claude_streaming`          |
| M-Claude-6  | ✅ Complete | Model selection             | `test_claude_model_selection`    |
| M-Claude-7  | ✅ Complete | Extended thinking (Pro/Max) | `test_claude_extended_thinking`  |
| M-Claude-8  | ✅ Complete | Artifact detection          | `test_claude_artifact_detection` |
| M-Claude-9  | ✅ Complete | Artifact streaming          | `test_claude_artifact_streaming` |
| M-Claude-10 | ✅ Complete | Projects (Pro/Max)          | `test_claude_projects`           |
| M-Claude-11 | ✅ Complete | Chat export                 | `test_claude_export`             |

**Gemini Adapter (M2.2.x)**

| Milestone  | Status      | Description                      | Test                             |
| ---------- | ----------- | -------------------------------- | -------------------------------- |
| M-Gemini-0 | ✅ Complete | Login verification               | `test_gemini_login_verification` |
| M-Gemini-1 | ✅ Complete | Chat history listing             | `test_gemini_list_chats`         |
| M-Gemini-2 | ✅ Complete | Load chat messages               | `test_gemini_load_chat_messages` |
| M-Gemini-3 | ✅ Complete | New chat creation                | `test_gemini_new_chat`           |
| M-Gemini-4 | ✅ Complete | Prompt submission                | `test_gemini_submit_prompt`      |
| M-Gemini-5 | ✅ Complete | Streaming observation            | `test_gemini_streaming`          |
| M-Gemini-6 | ✅ Complete | Quality mode selection           | `test_gemini_quality_mode`       |
| M-Gemini-7 | ✅ Complete | Deep research (Advanced)         | `test_gemini_deep_research`      |
| M-Gemini-8 | ✅ Complete | Gems                             | `test_gemini_gems`               |
| M-Gemini-9 | ✅ Complete | Workspace integration (Advanced) | `test_gemini_workspace`          |

**Grok Adapter (M2.3.x)**

| Milestone | Status      | Description            | Test                           |
| --------- | ----------- | ---------------------- | ------------------------------ |
| M-Grok-0  | ✅ Complete | Login verification     | `test_grok_login_verification` |
| M-Grok-1  | ✅ Complete | Chat history listing   | `test_grok_list_chats`         |
| M-Grok-2  | ✅ Complete | Load chat messages     | `test_grok_load_chat_messages` |
| M-Grok-3  | ✅ Complete | New chat creation      | `test_grok_new_chat`           |
| M-Grok-4  | ✅ Complete | Prompt submission      | `test_grok_submit_prompt`      |
| M-Grok-5  | ✅ Complete | Streaming observation  | `test_grok_streaming`          |
| M-Grok-6  | ✅ Complete | Model selection        | `test_grok_model_selection`    |
| M-Grok-7  | ✅ Complete | Think mode             | `test_grok_think_mode`         |
| M-Grok-8  | ✅ Complete | DeepSearch             | `test_grok_deepsearch`         |
| M-Grok-9  | ✅ Complete | Grok Imagine (Premium) | `test_grok_imagine`            |
| M-Grok-10 | ✅ Complete | Real-time X data       | `test_grok_realtime_data`      |

**DeepSeek Adapter (M2.4.x)**

| Milestone    | Status      | Description           | Test                               |
| ------------ | ----------- | --------------------- | ---------------------------------- |
| M-DeepSeek-0 | ✅ Complete | Login verification    | `test_deepseek_login_verification` |
| M-DeepSeek-1 | ✅ Complete | Chat history listing  | `test_deepseek_list_chats`         |
| M-DeepSeek-2 | ✅ Complete | Load chat messages    | `test_deepseek_load_chat_messages` |
| M-DeepSeek-3 | ✅ Complete | New chat creation     | `test_deepseek_new_chat`           |
| M-DeepSeek-4 | ✅ Complete | Prompt submission     | `test_deepseek_submit_prompt`      |
| M-DeepSeek-5 | ✅ Complete | Streaming observation | `test_deepseek_streaming`          |
| M-DeepSeek-6 | ✅ Complete | Model selection       | `test_deepseek_model_selection`    |
| M-DeepSeek-7 | ✅ Complete | Feature capabilities  | `test_deepseek_features`           |
| M-DeepSeek-8 | ✅ Complete | Chat export           | Manual verification                |

**Kimi Adapter (M2.5.x)**

| Milestone | Status      | Description             | Test                           |
| --------- | ----------- | ----------------------- | ------------------------------ |
| M-Kimi-0  | ✅ Complete | Login verification      | `test_kimi_login_verification` |
| M-Kimi-1  | ✅ Complete | Chat history listing    | `test_kimi_list_chats`         |
| M-Kimi-2  | ✅ Complete | Load chat messages      | `test_kimi_load_chat_messages` |
| M-Kimi-3  | ✅ Complete | New chat creation       | `test_kimi_new_chat`           |
| M-Kimi-4  | ✅ Complete | Prompt submission       | `test_kimi_submit_prompt`      |
| M-Kimi-5  | ✅ Complete | Streaming observation   | `test_kimi_streaming`          |
| M-Kimi-6  | ✅ Complete | Model/context selection | `test_kimi_model_selection`    |
| M-Kimi-7  | ✅ Complete | Feature capabilities    | `test_kimi_features`           |
| M-Kimi-8  | ✅ Complete | Chat export             | Manual verification            |

**chat.z.ai Adapter (M2.6.x)**

| Milestone   | Status      | Description           | Test                              |
| ----------- | ----------- | --------------------- | --------------------------------- |
| M-ChatZAI-0 | ✅ Complete | Login verification    | `test_chatzai_login_verification` |
| M-ChatZAI-1 | ✅ Complete | Chat history listing  | `test_chatzai_list_chats`         |
| M-ChatZAI-2 | ✅ Complete | Load chat messages    | `test_chatzai_load_chat_messages` |
| M-ChatZAI-3 | ✅ Complete | New chat creation     | `test_chatzai_new_chat`           |
| M-ChatZAI-4 | ✅ Complete | Prompt submission     | `test_chatzai_submit_prompt`      |
| M-ChatZAI-5 | ✅ Complete | Streaming observation | `test_chatzai_streaming`          |
| M-ChatZAI-6 | ✅ Complete | Model selection       | `test_chatzai_model_selection`    |
| M-ChatZAI-7 | ✅ Complete | Feature capabilities  | `test_chatzai_features`           |
| M-ChatZAI-8 | ✅ Complete | Chat export           | Manual verification               |

**Coding Agent Adapters (Existing)**

| Milestone | Status      | Description            |
| --------- | ----------- | ---------------------- |
| M2.C1     | 🚧 Pending  | OpenAI Codex adapter   |
| M2.C2     | 🚧 Pending  | Claude Code for Web    |
| M2.C3     | ✅ Complete | Google Jules adapter   |
| M2.C4     | 🚧 Pending  | GitHub Copilot adapter |
| M2.C5     | ✅ Complete | Cursor Web adapter     |

#### Phase 2.7: Chat Export Utility

**Purpose**: Standalone utility (`scripts/download-chats.ts`) for exporting full chat history from AI chat services to JSON files with markdown preservation. This supports data portability, backup, and analysis workflows.

**Repository**: Files are saved to `./chat-exports/` in JSON format with metadata and message arrays.

**Architecture**: Uses Playwright with persistent browser profiles for authenticated access. Each service has custom DOM selectors and message extraction logic.

**Architecture**: Maildir-based (inspired by email Maildir standard)

**Milestones**:

| Milestone                           | Status      | Description                                  | Git Commits                  |
| ----------------------------------- | ----------- | -------------------------------------------- | ---------------------------- |
| **Phase 1: Direct Export (Legacy)** |             |                                              |                              |
| M-Export-0                          | ✅ Complete | Chat export framework and CLI                | Initial commit               |
| M-Export-1                          | ✅ Complete | ChatGPT export implementation                | Initial commit               |
| M-Export-2                          | ✅ Complete | Claude export implementation                 | Initial commit               |
| M-Export-3                          | ✅ Complete | Gemini export implementation                 | e2f3d0e7, 46b10e9f, fb4d3e1d |
| M-Export-4                          | ✅ Complete | Grok export with infinite scroll             | (current session)            |
| **Phase 2: Maildir Architecture**   |             |                                              |                              |
| M-Export-Mail-0                     | ✅ Complete | Maildir architecture design and interfaces   | (current session)            |
| M-Export-Mail-1                     | ✅ Complete | ChatMaildir core implementation              | (current session)            |
| M-Export-Mail-2                     | ✅ Complete | CLI commands (discover/download/sync/resume) | (current session)            |
| M-Export-Mail-3                     | ✅ Complete | Documentation (Maildir-Chat-Export.md)       | (current session)            |
| M-Export-Mail-4                     | ✅ Complete | Integration with message extractors          | 5aa7b4a                      |
| M-Export-Mail-5                     | ✅ Complete | Parallel worker pool implementation          | fe9dcb7                      |
| M-Export-Mail-6                     | ✅ Complete | Migration tool from legacy format            | 6748b64                      |
| **Phase 3: New Services**           |             |                                              |                              |
| M-Export-5                          | 🚧 Pending  | DeepSeek export implementation               | —                            |
| M-Export-6                          | 🚧 Pending  | Kimi export implementation                   | —                            |
| M-Export-7                          | 🚧 Pending  | chat.z.ai export implementation              | —                            |
| **Phase 4: Incremental Updates**    |             |                                              |                              |
| M-Export-Incr-0                     | ✅ Complete | Design incremental update strategy           | a28a493                      |
| M-Export-Incr-1                     | ✅ Complete | Track message counts and last update times   | a28a493                      |
| M-Export-Incr-2                     | ✅ Complete | Detect and download new messages             | a28a493                      |
| M-Export-Incr-3                     | ✅ Complete | Update existing chats in cur/                | a28a493                      |
| **Phase 5: File Attachments**       |             |                                              |                              |
| M-Export-Files-0                    | ✅ Complete | Design file storage structure                | ee12edd                      |
| M-Export-Files-1                    | ✅ Complete | Extract and download files per service       | ee12edd                      |
| M-Export-Files-2                    | ✅ Complete | Store files with proper metadata             | ee12edd                      |
| M-Export-Files-3                    | ✅ Complete | Support images, PDFs, documents, etc.        | ee12edd                      |
| **Phase 6: Canvas/Artifacts**       |             |                                              |                              |
| M-Export-Canvas-0                   | ✅ Complete | Research Canvas/Artifacts per service        | fddbcdf                      |
| M-Export-Canvas-1                   | ✅ Complete | Extract Canvas/Artifacts content             | fddbcdf                      |
| M-Export-Canvas-2                   | ✅ Complete | Store as files with version history          | fddbcdf                      |
| M-Export-Canvas-3                   | ✅ Complete | Support interactive previews                 | fddbcdf                      |
| **Phase 7: Thoughts/Sources**       |             |                                              |                              |
| M-Export-Thoughts-0                 | ✅ Complete | Design email mapping for thoughts/sources    | fe72f74                      |
| M-Export-Thoughts-1                 | ✅ Complete | Extract agent reasoning/thinking             | fe72f74                      |
| M-Export-Thoughts-2                 | ✅ Complete | Extract and preserve source links            | fe72f74                      |
| M-Export-Thoughts-3                 | ✅ Complete | Represent as message metadata/headers        | fe72f74                      |
| **Phase 8: Message Branches**       |             |                                              |                              |
| M-Export-Branches-0                 | ✅ Complete | Design email threading for edit branches     | 6dbf0ed                      |
| M-Export-Branches-1                 | ✅ Complete | Track message edit history                   | 6dbf0ed                      |
| M-Export-Branches-2                 | ✅ Complete | Implement Message-ID/In-Reply-To headers     | 6dbf0ed                      |
| M-Export-Branches-3                 | ✅ Complete | Export full conversation tree                | 6dbf0ed                      |

**Maildir Architecture (M-Export-Mail-0 through M-Export-Mail-3)**:

The chat export system now uses the **Maildir standard** (from email systems) for reliable, lock-free state management:

**Directory Structure**:

```
chat-exports/
└── {service}/           # chatgpt, claude, gemini, grok
    ├── new/             # Chats discovered but not yet downloaded
    ├── tmp/             # Chats currently being downloaded
    └── cur/             # Chats fully downloaded
```

**Benefits**:

- ✅ **Atomic operations** - All state transitions use atomic filesystem operations
- ✅ **Parallel downloads** - Multiple workers can download concurrently without locks
- ✅ **Resume capability** - Interrupted downloads can be resumed
- ✅ **Incremental sync** - Only download new chats on subsequent runs
- ✅ **Crash-safe** - Process crashes leave state recoverable

**Workflow**:

1. **Discovery**: List all chats → create metadata stubs in `new/`
2. **Download**: Claim chat from `new/` → download messages → move to `cur/`
3. **Resume**: Move incomplete downloads from `tmp/` back to `new/`

**New Commands** (`scripts/chat-sync.ts`):

```bash
# Discover all chats (adds to new/)
npx ts-node scripts/chat-sync.ts discover chatgpt

# Download chats from new/ to cur/
npx ts-node scripts/chat-sync.ts download chatgpt

# Combined discover + download
npx ts-node scripts/chat-sync.ts sync gemini

# Resume interrupted downloads
npx ts-node scripts/chat-sync.ts resume grok

# Show statistics
npx ts-node scripts/chat-sync.ts stats claude
```

**Shared Abstractions** (`scripts/chat-export-interfaces.ts`):

Core interfaces used by all chat exporters:

- **`ChatMetadata`** - Chat discovery metadata (chatId, url, title, service, discoveredAt)
- **`ChatMessage`** - Individual message (role, content, timestamp)
- **`ChatExport`** - Complete chat export (metadata + messages)
- **`ServiceConfig`** - Service-specific configuration (URLs, selectors, patterns)
- **`IChatServiceAdapter`** - Interface for service-specific extractors
  - `listChats(page)` - Discover all chats from service
  - `extractMessages(page, metadata)` - Extract messages from a chat
  - Optional: `navigateToChatList()`, `handleInfiniteScroll()`
- **`IMaildirManager`** - Interface for Maildir state management
  - `addDiscoveredChat()`, `claimChatForDownload()`, `completeChatDownload()`
  - `failChatDownload()`, `resumeInterrupted()`, `getStats()`
- **`MessageExtractionPattern`** - Enum of extraction strategies
  - `CUSTOM_ELEMENTS` (Gemini), `DATA_ATTRIBUTES` (ChatGPT)
  - `BUTTON_PROXIMITY` (Grok), `ARIA_ARTICLES` (Claude), `CLASS_BASED`

**References**:

- Architecture: `docs/Maildir-Chat-Export.md`
- Interfaces: `scripts/chat-export-interfaces.ts`
- Implementation: `scripts/chat-sync.ts`
- Investigation Guide: `docs/Chat-Export-Investigation-Guide.md`
- Maildir spec: <https://cr.yp.to/proto/maildir.html>

---

**Phase 4: Incremental Updates (M-Export-Incr-0 through M-Export-Incr-3)**:

Support incremental synchronization to detect and download new content without re-downloading entire chat histories.

**Goals**:

- **New chat threads**: Discover chats created since last sync
- **New messages**: Detect messages added to existing conversations
- **Efficient updates**: Only download what changed, not full re-export

**Approach**:

1. Store `lastSyncedAt` timestamp and `messageCount` in chat metadata (in `cur/`)
2. During discovery, check if chat exists in `cur/` via `ChatMaildir.isChatDownloaded()`
3. For existing chats: Compare current message count with stored count
4. If counts differ: Re-download and update chat in `cur/` (atomic replace)
5. Track update history for auditability

**Example Workflow**:

```bash
# Initial sync
npx ts-node scripts/chat-sync.ts sync chatgpt

# Later: incremental update (discovers new chats + updates existing)
npx ts-node scripts/chat-sync.ts sync chatgpt --incremental
```

---

**Phase 5: File Attachments (M-Export-Files-0 through M-Export-Files-3)**:

Download and archive file attachments shared in chat conversations.

**Goals**:

- **Extract file metadata**: URLs, names, types, sizes from chat UI
- **Download files**: Fetch and store locally alongside chat export
- **Reference in metadata**: Link files to messages in JSON structure
- **Support common types**: Images (PNG, JPG), PDFs, documents (DOCX, TXT), code files

**Storage Structure**:

```
chat-exports/
└── chatgpt/
    └── cur/
        ├── 1234567.chatid.chatgpt                    # Chat JSON
        └── attachments/
            └── chatid/
                ├── image1.png
                ├── document.pdf
                └── code.py
```

**Metadata Format**:

```json
{
  "metadata": { ... },
  "messages": [
    {
      "role": "user",
      "content": "Here's the image",
      "attachments": [
        {
          "filename": "image1.png",
          "path": "attachments/chatid/image1.png",
          "type": "image/png",
          "size": 102400,
          "url": "https://..."
        }
      ]
    }
  ]
}
```

---

**Phase 6: Canvas/Artifacts (M-Export-Canvas-0 through M-Export-Canvas-3)**:

Export interactive Canvas documents (ChatGPT) and Artifacts (Claude) as standalone files.

**Background**:

- **ChatGPT Canvas** ([launched Oct 2024](https://medium.com/@cognidownunder/chatgpt-4-0-canvas-vs-claude-3-5-artifacts-a-deep-dive-into-ai-workspaces-6afeecb1e093)): Side-by-side editing interface for text/code with version control
- **Claude Artifacts** ([launched July 2024](https://altar.io/next-gen-of-human-ai-collaboration/)): Split-screen view with live code preview and interactive elements

Both create **secondary documents** alongside the chat that should be exported as separate files.

**Goals**:

- **Detect Canvas/Artifacts**: Identify when chat contains Canvas/Artifact content
- **Extract content**: Pull document/code with full formatting
- **Store as files**: Save as `.html`, `.md`, `.py`, etc. based on content type
- **Version history**: Track edits if service provides version history
- **Link to messages**: Reference Canvas/Artifact from originating message

**Storage Structure**:

```
chat-exports/
└── chatgpt/
    └── cur/
        ├── 1234567.chatid.chatgpt                    # Chat JSON
        └── canvas/
            └── chatid/
                ├── canvas-001.md                      # Markdown document
                ├── canvas-001-v2.md                   # Version 2
                └── canvas-002.html                    # HTML artifact
```

**Metadata Example**:

```json
{
  "role": "assistant",
  "content": "I've created a document for you",
  "canvas": {
    "id": "canvas-001",
    "type": "markdown",
    "path": "canvas/chatid/canvas-001.md",
    "versions": [
      { "version": 1, "path": "canvas/chatid/canvas-001.md" },
      { "version": 2, "path": "canvas/chatid/canvas-001-v2.md" }
    ]
  }
}
```

**References**:

- [ChatGPT Canvas vs Claude Artifacts](https://medium.com/@cognidownunder/chatgpt-4-0-canvas-vs-claude-3-5-artifacts-a-deep-dive-into-ai-workspaces-6afeecb1e093)
- [Canvas for coding comparison](https://blog.getbind.co/2024/10/04/what-is-chatgpt-canvas-how-does-it-compare-to-claude-ai-alternatives/)
- [Next Gen AI Collaboration](https://altar.io/next-gen-of-human-ai-collaboration/)

---

**Phase 7: Thoughts/Sources (M-Export-Thoughts-0 through M-Export-Thoughts-3)**:

Extract agent reasoning (thinking process) and sources used during response generation.

**Background**:

Many AI services show additional context when you click "Sources" or "Thinking" below messages:

- **Claude**: Shows reasoning steps and web sources used
- **ChatGPT**: Displays search results and references
- **Perplexity**: Lists all sources with citations

This is similar to **email threading metadata** (References, In-Reply-To headers) and **quoted text**.

**Email Mapping**:

| AI Concept     | Email Equivalent      | Implementation                                   |
| -------------- | --------------------- | ------------------------------------------------ |
| Agent thinking | X-Reasoning header    | Custom header with reasoning text                |
| Sources        | References/See-Also   | List of URLs in X-Sources header                 |
| Citations      | Quoted text (>)       | Inline citations in message content              |
| Search queries | X-Search-Query header | Queries used to find information                 |
| Tool calls     | X-Tool-Use header     | JSON of tool invocations (calculator, web, etc.) |

**Metadata Example**:

```json
{
  "role": "assistant",
  "content": "Based on my research...",
  "metadata": {
    "thinking": "Let me search for the latest information on this topic...",
    "sources": [
      { "url": "https://example.com/article", "title": "Article Title" },
      { "url": "https://research.org/paper", "title": "Research Paper" }
    ],
    "searches": ["latest AI developments 2025"],
    "tools": [{ "name": "web_search", "query": "AI news" }]
  }
}
```

---

**Phase 8: Message Branches (M-Export-Branches-0 through M-Export-Branches-3)**:

Support message editing and conversation branches using email threading concepts.

**Background**:

AI chat services allow editing messages, which creates **conversation branches**:

1. User sends message A
2. Assistant responds with B
3. User edits A → creates A', which gets response B'
4. Now there are two branches: A→B and A'→B'
5. Each branch can have further edits, creating a tree structure

This maps **perfectly to email threading**!

**Email Threading Model**:

```
Message-ID: <msg-001@chatgpt.com>        # Original message A
Content: Original user question

Message-ID: <msg-002@chatgpt.com>        # Assistant response B
In-Reply-To: <msg-001@chatgpt.com>
References: <msg-001@chatgpt.com>
Content: Assistant answer based on A

Message-ID: <msg-003@chatgpt.com>        # Edited version A'
In-Reply-To: <msg-001@chatgpt.com>       # Child of A
References: <msg-001@chatgpt.com>
X-Edit-Of: <msg-001@chatgpt.com>         # Indicates this is an edit
Content: Edited user question

Message-ID: <msg-004@chatgpt.com>        # New response B'
In-Reply-To: <msg-003@chatgpt.com>       # Child of A'
References: <msg-001@chatgpt.com> <msg-003@chatgpt.com>
Content: Assistant answer based on A'
```

**Maildir Storage**:

Each message version is a **separate file** with proper threading headers:

```
chat-exports/
└── chatgpt/
    └── cur/
        └── chatid/
            ├── msg-001.eml     # Original message A
            ├── msg-002.eml     # Response B (thread: A)
            ├── msg-003.eml     # Edit A' (thread: A)
            ├── msg-004.eml     # Response B' (thread: A → A')
            └── index.json      # Thread index with tree structure
```

**Benefits**:

- ✅ **Natural tree visualization**: Email clients show thread trees perfectly
- ✅ **Standard format**: Uses RFC 5322 Message-ID/References headers
- ✅ **Import to email**: Can import to Thunderbird, Gmail, etc.
- ✅ **Preserves all versions**: No data loss from edits

**Example Thread Tree** (as seen in email client):

```
└─ Original question (msg-001)
   ├─ Assistant response (msg-002)
   └─ Edited question (msg-003) [Edit]
      └─ New assistant response (msg-004)
```

---

**Legacy Direct Export (M-Export-0 through M-Export-4)**:

The original `download-chats.ts` script downloads chats directly without state management. It remains functional but will be deprecated in favor of the Maildir architecture.

**Key Features**:

- [x] **Service abstraction**: `ServiceConfig` interface for URL patterns, selectors, extraction logic
- [x] **Authentication**: Uses persistent browser profiles from `~/.local/share/agent-browser-profiles/`
- [x] **Anti-detection**: Proper flags to bypass Cloudflare CAPTCHA
- [x] **Infinite scroll**: Automatic loading of full chat history via scroll detection
- [x] **Special UI handling**: Command menu dialogs (Grok), custom elements (Gemini), shadow DOM
- [x] **Markdown preservation**: Extracts message content with formatting intact
- [x] **JSON export format**:
  ```json
  {
    "metadata": {
      "service": "grok",
      "chatId": "abc123",
      "title": "Chat Title",
      "url": "https://grok.com/c/abc123",
      "exportedAt": "2026-01-25T12:00:00Z",
      "messageCount": 42
    },
    "messages": [
      { "role": "user", "content": "..." },
      { "role": "assistant", "content": "..." }
    ]
  }
  ```

**Implementation Details**:

- **ChatGPT** (M-Export-1): Uses `data-message-author-role` attributes for message detection
- **Claude** (M-Export-2): Button-based detection (Edit for user, feedback for assistant)
- **Gemini** (M-Export-3): Custom elements (`user-query`, `model-response`), `domcontentloaded` wait
- **Grok** (M-Export-4): Command menu dialog with infinite scroll, button proximity detection

**Usage**:

```bash
# Export all chats from a service
npx ts-node scripts/download-chats.ts gemini

# Export specific chat
npx ts-node scripts/download-chats.ts grok --chat "https://grok.com/c/abc123"

# Limit export with debug mode
npx ts-node scripts/download-chats.ts chatgpt --limit 10 --debug --visible
```

**Export Statistics (as of 2026-01-25)**:

| Service | Chats Exported | Notes                                          |
| ------- | -------------- | ---------------------------------------------- |
| ChatGPT | 775            | Full history (legacy format)                   |
| Claude  | 9              | Full history (legacy format)                   |
| Gemini  | 14             | Custom elements extraction (legacy format)     |
| Grok    | 207/396 (52%)  | Infinite scroll, background export in progress |

**Note**: Legacy exports use direct download format. Future exports will use Maildir architecture.

**References**:

- Script: `scripts/download-chats.ts`
- Profile setup: [Agent-Browser-Profiles.md](../../../specs/Agent-Browsers/Agent-Browser-Profiles.md)
- Compositor detection: Auto-detects nested Wayland compositor for GUI environments

---

#### Phase 2.5: Live Integration Testing

**Purpose**: Validate adapters against real third-party websites with authenticated browser profiles. The mock-based unit tests (M-ChatGPT-\*, M-Claude-\*, etc.) test adapter logic in isolation but do not verify that selectors match real DOM structures. These live tests fill that gap.

**Prerequisites**: M0.L (Manual Login Setup) must be completed first to create authenticated browser profiles.

**Development Guide**: See [Browser-Automation-Development-Guide.md](../../Browser-Automation-Development-Guide.md) for:

- Interactive exploration workflow using Playwright MCP
- Selector discovery via accessibility tree snapshots
- Anti-detection flags required to bypass Cloudflare CAPTCHA
- Common issues and solutions (resource errors, profile mismatches, etc.)
- ChatGPT selector reference (example for other services)

**Critical Implementation Details**:

1. **Anti-Detection Flags Required**: Services use Cloudflare bot detection. Tests must use:

   ```typescript
   args: [
     '--disable-blink-features=AutomationControlled',
     '--disable-features=AutomationControlled',
     '--no-first-run',
     '--disable-infobars',
   ],
   ignoreDefaultArgs: ['--enable-automation'],
   ```

2. **Slow Typing Required**: Use `pressSequentially()` instead of `fill()` to trigger JavaScript event handlers properly. Submit buttons may remain disabled without proper key events.

3. **Visible Mode for Development**: Use visible (non-headless) mode during development. Headless mode triggers more aggressive bot detection.

4. **Profile Path**: Use the consolidated `dev-all-services` profile at:
   `~/.local/share/agent-browser-profiles/dev-all-services/browsers/chromium`

**Execution**: Live tests are skipped in CI and run locally with `--features live-tests`. They require:

- Authenticated browser profiles (use `scripts/verify-logins.ts` to check)
- Network access to third-party websites
- Manual verification for tests that could trigger rate limits or account flags

**Verification Script**: `npx ts-node scripts/verify-logins.ts [--service <name>] [--debug]`

| Milestone       | Status      | Description                                         | Test Command               |
| --------------- | ----------- | --------------------------------------------------- | -------------------------- |
| M-Live-0        | ✅ Complete | Live test framework and profile loading             | `just test-live-framework` |
| M-Live-ChatGPT  | ✅ Complete | Validate ChatGPT adapter against chatgpt.com        | `just test-live-chatgpt`   |
| M-Live-Claude   | ✅ Complete | Validate Claude adapter against claude.ai           | `just test-live-claude`    |
| M-Live-Gemini   | ✅ Complete | Validate Gemini adapter against gemini.google.com   | `just test-live-gemini`    |
| M-Live-Grok     | ✅ Complete | Validate Grok adapter against grok.com              | `just test-live-grok`      |
| M-Live-DeepSeek | ✅ Complete | Validate DeepSeek adapter against chat.deepseek.com | `just test-live-deepseek`  |
| M-Live-Kimi     | ✅ Complete | Validate Kimi adapter against kimi.moonshot.cn      | `just test-live-kimi`      |
| M-Live-ChatZAI  | ✅ Complete | Validate chat.z.ai adapter against chat.z.ai        | `just test-live-chatzai`   |

**Live Test Scope** (per adapter):

- [ ] Login state detection (verify selectors find auth indicators)
- [ ] Chat history listing (verify sidebar selectors work)
- [ ] New chat creation (verify navigation and input readiness)
- [ ] Prompt submission (submit simple prompt, verify response received)
- [ ] Streaming observation (verify MutationObserver captures real streaming)
- [ ] Model/feature toggles (verify UI controls are found and clickable)

**Recommended Development Workflow**:

1. Use Playwright MCP to explore the service UI interactively
2. Take accessibility tree snapshots (`browser_snapshot`) to discover selectors
3. Document selectors in the adapter's status file
4. Write automated test using discovered selectors
5. Run with `--debug` and visible mode to verify
6. Add to test suite once stable

**Cleanup**: Once live tests are stable and passing, the following should be removed:

- Mock-based adapter unit tests (`electron-app/src/main/browser-automation/adapters/__tests__/*-adapter.test.ts`)
- Mock server code that mimics third-party service DOM structures (embedded in test files)
- Any standalone mock server endpoints for chat services in `tests/tools/mock-cloud-agent-service/`

The mock infrastructure adds maintenance burden without providing meaningful validation that selectors work against real services.

#### Phase 3: CLI Integration

| Milestone | Status      | Description                 |
| --------- | ----------- | --------------------------- |
| M3        | ✅ Complete | CLI commands and monitoring |

#### Phase 4: Hardening

| Milestone | Status     | Description                              |
| --------- | ---------- | ---------------------------------------- |
| M4        | 🚧 Pending | Anti-detection, retry logic, performance |

---

### Phase 0: Foundation

#### M0. Agent Browser Profiles (✅ COMPLETE)

**Crate**: `crates/agent-browser-profiles`

Implements the [Agent-Browser-Profiles.md](../../../specs/Agent-Browsers/Agent-Browser-Profiles.md) specification.

**Delivered:**

- [x] Cross-platform base directory resolution (Linux: `$XDG_DATA_HOME`, macOS: `~/Library/Application Support`, Windows: `%APPDATA%`)
- [x] Profile name validation (lowercase slugs: `[a-z0-9][a-z0-9-_]{0,62}`)
- [x] Metadata parsing and validation (schema v1)
- [x] Profile discovery by login expectations (origin + optional username)
- [x] Environment variable overrides (`AGENT_BROWSER_PROFILES_DIR`, `AGENT_BROWSER_PROFILE`)
- [x] Default profile handling (reserved name: `default`)
- [x] Forward-compatible unknown-field tolerance

**Key Source Files:**

- `crates/agent-browser-profiles/src/lib.rs`

**Verification:**

```bash
just test-rust-single profile_name_validation
just test-rust-single discovery_matches_profile
just test-rust-single env_override_base_dir
```

---

#### M0.MCP. MCP Server Evaluation and Setup (✅ COMPLETE)

**Goal:** Evaluate existing MCP servers and Claude Code skills for browser automation to accelerate development.

**Why This Milestone First:** Using existing MCP servers like [Microsoft Playwright MCP](https://github.com/microsoft/playwright-mcp) or the [Playwright Skill](https://github.com/lackeyjb/playwright-skill) can significantly accelerate the development of browser automation by providing:

- Interactive browser control during development
- Quick prototyping of selectors and flows
- Visible browser execution for debugging
- Direct access to Playwright's accessibility tree

**MCP Options Evaluated:**

| MCP Server                                 | Source                                                                      | Key Features                                                                      | Result                  |
| ------------------------------------------ | --------------------------------------------------------------------------- | --------------------------------------------------------------------------------- | ----------------------- |
| `@playwright/mcp`                          | [Microsoft](https://github.com/microsoft/playwright-mcp)                    | Official, accessibility-tree based, `--user-data-dir` support, `--extension` mode | ✅ Selected and working |
| `@executeautomation/playwright-mcp-server` | [ExecuteAutomation](https://github.com/executeautomation/mcp-playwright)    | Community, comprehensive tool set                                                 | Not evaluated           |
| `playwright-skill`                         | [lackeyjb](https://github.com/lackeyjb/playwright-skill)                    | Claude Code Skill, custom code generation                                         | Not evaluated           |
| `puppeteer-real-browser-mcp-server`        | [withLinda](https://github.com/withLinda/puppeteer-real-browser-mcp-server) | Anti-detection, stealth mode                                                      | Not evaluated           |

**Deliverables:**

- [x] Install and configure Microsoft Playwright MCP
- [x] Test `--user-data-dir` integration with Agent Browser Profiles
- [x] Verify profile path: `<AGENT_BROWSER_PROFILES_DIR>/<profile>/browsers/chromium`
- [x] Document working configuration in [Playwright-MCP-Guide.md](../../Playwright-MCP-Guide.md)
- [ ] Evaluate Playwright Skill for complex automation tasks (deferred)

**Working Configuration (for Claude Code in Nix environment):**

```bash
# Get the chromium path from nix
CHROMIUM_PATH=$(which chromium)

# Add the MCP with proper configuration
claude mcp add-json playwright "{
  \"command\": \"npx\",
  \"args\": [
    \"@playwright/mcp@latest\",
    \"--browser\", \"chromium\",
    \"--executable-path\", \"$CHROMIUM_PATH\",
    \"--user-data-dir\", \"$HOME/.local/share/agent-browser-profiles/default/browsers/chromium\"
  ],
  \"env\": {
    \"PLAYWRIGHT_BROWSERS_PATH\": \"$PLAYWRIGHT_BROWSERS_PATH\"
  }
}"
```

**Key Configuration Notes:**

- Must use `--browser chromium` (not default `chrome`) for Nix environments
- Must specify `--executable-path` pointing to Nix-provided chromium
- Environment variable `PLAYWRIGHT_BROWSERS_PATH` alone is insufficient
- Use `--dangerously-skip-permissions` for non-interactive automation

**Configuration for `~/.claude.json`:**

```json
{
  "mcpServers": {
    "playwright": {
      "command": "npx",
      "args": [
        "@playwright/mcp@latest",
        "--browser",
        "chromium",
        "--executable-path",
        "/nix/store/.../bin/chromium",
        "--user-data-dir",
        "~/.local/share/agent-browser-profiles/default/browsers/chromium"
      ],
      "env": {
        "PLAYWRIGHT_BROWSERS_PATH": "/nix/store/.../playwright-browsers"
      }
    }
  }
}
```

**Success Criteria:**

- [x] MCP server launches successfully
- [x] Browser opens with specified user data directory
- [x] Profile directory is created/used correctly
- [x] Can navigate to a test URL via MCP commands

**Guide:** See [Playwright-MCP-Guide.md](../../Playwright-MCP-Guide.md) for complete setup instructions, troubleshooting, and usage examples.

**References:**

- [Microsoft Playwright MCP](https://github.com/microsoft/playwright-mcp)
- [Using Playwright MCP with Claude Code](https://til.simonwillison.net/claude-code/playwright-mcp-claude-code)
- [Playwright MCP Guide](https://medium.com/@bluudit/playwright-mcp-comprehensive-guide-to-ai-powered-browser-automation-in-2025-712c9fd6cffa)

---

#### M0.L. Manual Login Setup (✅ COMPLETE)

**Goal:** Create browser profiles and complete manual login to each target service. This is a one-time setup step that requires user interaction.

**Completed**: 2026-01-23 using consolidated `dev-all-services` profile approach.

**Why Manual Login:** AI services use sophisticated bot detection. The safest approach is:

1. Create a persistent browser profile
2. User completes login manually in a visible browser
3. Authentication state (cookies, localStorage) persists in the profile
4. Subsequent automation uses the authenticated profile headlessly

**Recommended Approach: Consolidated Profile**

For development, use a single profile for all services instead of separate profiles:

```bash
# Create consolidated profile
mkdir -p ~/.local/share/agent-browser-profiles/dev-all-services/browsers/chromium

# Configure Playwright MCP in ~/.claude.json to use this profile
# Then use Claude Code with Playwright MCP to navigate to each service and login
```

**Step-by-Step Setup (using Playwright MCP):**

1. Configure Playwright MCP with the profile path (see [Playwright-MCP-Guide.md](../../Playwright-MCP-Guide.md))
2. Restart Claude Code to load the MCP config
3. Use `browser_navigate` to open each service
4. User completes login in the visible browser
5. Navigate to another page (e.g., Settings) before closing to ensure cookies flush to disk

**Services to Login:**

| Service | Login URL         | Actions                                   |
| ------- | ----------------- | ----------------------------------------- |
| ChatGPT | chatgpt.com       | Sign in with email/Google/Microsoft/Apple |
| Claude  | claude.ai         | Sign in with email/Google                 |
| Gemini  | gemini.google.com | Sign in with Google account               |
| Grok    | grok.com          | Sign in with X (Twitter) account          |
| GitHub  | github.com        | Sign in with username/password + 2FA      |

**Profile Metadata:**

Create `metadata.json` in the profile directory:

```json
{
  "schemaVersion": 1,
  "profileName": "dev-all-services",
  "description": "Consolidated development profile for all services",
  "createdAt": "2026-01-22T21:48:27Z",
  "updatedAt": "2026-01-23T14:00:00Z",
  "createdBy": ["manual", "v1.0.0"],
  "loginExpectations": [
    { "origins": ["https://github.com"], "verified": true },
    { "origins": ["https://chatgpt.com"], "verified": true },
    { "origins": ["https://claude.ai"], "verified": true },
    { "origins": ["https://gemini.google.com"], "verified": true },
    { "origins": ["https://grok.com"], "verified": true }
  ],
  "notes": "Headless verification triggers Cloudflare CAPTCHA - use visible mode."
}
```

**Acceptance Checklist:**

- [x] `dev-all-services` profile created
- [x] ChatGPT logged in and verified
- [x] Claude logged in (may need refresh)
- [x] Gemini logged in (may need refresh)
- [x] Grok logged in (may need refresh)
- [x] GitHub logged in (may need refresh)

**Important Notes:**

- Always restart Claude Code after changing MCP config
- Navigate to another page after login to flush cookies
- See [Browser-Automation-Development-Guide.md](../../Browser-Automation-Development-Guide.md) for troubleshooting

---

#### M0.V. Login Verification with Non-Destructive Actions (✅ COMPLETE)

**Goal:** Verify that logins were successfully persisted by performing non-destructive read-only actions on each service.

**Completed**: 2026-01-23. ChatGPT verified via automated script; other services verified interactively via Playwright MCP.

**Verification Script:**

```bash
# Run verification for all services (uses visible mode due to Cloudflare)
npx ts-node scripts/verify-logins.ts

# Run for specific service with debug output
npx ts-node scripts/verify-logins.ts --service ChatGPT --debug

# Use specific profile
npx ts-node scripts/verify-logins.ts --profile dev-all-services
```

**Critical: Anti-Detection Flags Required**

Services use Cloudflare bot detection. The verification script must use these flags:

```typescript
context = await chromium.launchPersistentContext(profilePath, {
  headless: false, // Visible mode recommended
  executablePath: chromiumPath,
  args: [
    '--disable-blink-features=AutomationControlled',
    '--disable-features=AutomationControlled',
    '--no-first-run',
    '--disable-infobars',
  ],
  ignoreDefaultArgs: ['--enable-automation'],
});
```

**Verification Selectors by Service:**

| Service     | Logged-In Selector                      | Notes                                |
| ----------- | --------------------------------------- | ------------------------------------ |
| **ChatGPT** | `[aria-label="Open profile menu"]`      | ✅ Working                           |
| **Claude**  | `button:has-text("Max plan")`           | Needs selector tuning                |
| **Gemini**  | `button[aria-label*="Google Account"]`  | Needs re-login (cookies not present) |
| **Grok**    | `img[src*="pbs.twimg.com"]`             | Needs selector tuning                |
| **GitHub**  | `summary[aria-label="View profile..."]` | Needs selector tuning                |

**Interactive Verification (Playwright MCP):**

For services where automated verification is unreliable, use Playwright MCP:

```
1. Navigate to the service with browser_navigate
2. Take snapshot with browser_snapshot
3. Look for user-identifying elements (email, avatar, plan name)
```

**Verification Results (2026-01-23):**

| Service | Automated | Interactive | Notes                          |
| ------- | --------- | ----------- | ------------------------------ |
| ChatGPT | ✅        | ✅          | Email visible in sidebar       |
| Claude  | ❌        | ✅          | "Max plan" visible via MCP     |
| Gemini  | ❌        | ✅          | Account avatar visible via MCP |
| Grok    | ❌        | ✅          | Projects visible via MCP       |
| GitHub  | ❌        | ✅          | Dashboard visible via MCP      |

**Next Steps:**

- Tune selectors for each service based on actual accessibility tree
- Add selectors to `scripts/verify-logins.ts`
- Document stable selectors in service-specific status files

**References:**

- [Browser-Automation-Development-Guide.md](../../Browser-Automation-Development-Guide.md) - Development workflow and troubleshooting
- [Playwright-MCP-Guide.md](../../Playwright-MCP-Guide.md) - MCP configuration
  | **Claude** | Settings → Privacy → Export | Sends zip to email |
  | **Gemini** | No native export | Use extension or verify via sidebar |
  | **Grok** | Check profile settings | Limited export options |

**Deliverables:**

- [ ] Verification script for all services
- [ ] `ah profile verify <profile-name>` CLI command
- [ ] Verification results logged to profile metadata (`lastVerified` field)
- [ ] Clear error messages for failed verifications

**Success Criteria (automated tests):**

- [ ] Each profile passes login verification
- [ ] Verification runs headlessly (no visible browser)
- [ ] Verification completes in < 30s per service
- [ ] Failed verification produces actionable error message

**Test Command:**

```bash
# Verify all profiles
ah profile verify --all

# Verify specific profile
ah profile verify chatgpt-main

# Expected output:
# ✅ chatgpt-main: Logged in as user@example.com
# ✅ claude-main: Logged in as user@example.com
# ❌ gemini-main: Session expired - please re-login
```

---

#### M0.1. Generic Chat Interface Abstraction (🚧 PENDING)

> **Note**: There are two parallel design approaches:
>
> 1. **TypeScript Interfaces** (electron-app): ✅ Complete implementation
> 2. **Rust Traits** (crates/cloud-providers): 🚧 Design specification

**Goal**: Define abstractions for chat-based AI services that handle prompt submission, response extraction, chat history management, and service-specific features.

**TypeScript Implementation**: [ChatServiceAdapter.design.md](../../../electron-app/src/main/browser-automation/adapters/docs/ChatServiceAdapter.design.md)

**Rust Design**: [ChatInterface-Design.md](../../../crates/cloud-providers/docs/ChatInterface-Design.md)

**Core Abstractions:**

- `ChatCapabilities` - Feature discovery (`supports(feature)`)
- `ChatInterface` - Prompt/response operations with streaming
- `ChatHistoryProvider` - Chat history management (list, load, create, delete)
- `ChatStreamEvent` - Unified streaming event model
- Service-specific strongly-typed adapter classes/traits

**Success Criteria (automated tests):**

- [ ] All TypeScript interfaces compile with strict mode
- [ ] All Rust traits compile and are object-safe
- [ ] Mock implementations pass all interface/trait bounds
- [ ] Selector fallback chains work correctly
- [ ] Stream events serialize/deserialize correctly
- [ ] A page holds at most one live `ChatSession`, in the Rust traits and in the
      TypeScript adapters (`electron-app/src/main/browser-automation/adapters/base-adapter.ts`):
      a second `load_chat`/`new_chat` on a held page, and a `ChatInterface` call on it from
      outside its session, fail with `PageInUse` and leave the page unchanged
      ([ChatInterface-Design.md § ChatHistoryProvider](../../../crates/cloud-providers/docs/ChatInterface-Design.md#3-chathistoryprovider---history-management));
      the streaming contract suite's two-sessions-on-one-page scenario passes

**Test Command:**

```bash
# TypeScript tests
yarn workspace electron-app test --grep "chat-interface"
yarn workspace electron-app test --grep "chat-capabilities"
yarn workspace electron-app test --grep "chat-stream-events"

# Rust tests
just test-rust-single chat_interface
just test-rust-single chat_capabilities
just test-rust-single chat_stream_events
```

---

#### M0.2. Mock Chat Service for Testing (🚧 PENDING)

**Goal**: Extend the mock provider site with a generic chat interface that simulates prompt/response cycles, enabling deterministic testing of chat automation without external dependencies.

**Deliverables:**

- [ ] `/chat` endpoint in `tests/tools/mock-cloud-agent-service/server.ts`:
  - Renders a chat interface with input, submit button, and response area
  - Simulates streaming response with configurable delay
  - Echoes prompt in response for verification
- [ ] Mock chat page uses the same selectors as the `ChatInterface` trait expects
- [ ] Playwright test that submits a prompt and verifies streamed response

**Success Criteria (automated tests):**

- [ ] Mock chat page loads without errors
- [ ] Playwright can fill input, click submit, and read response
- [ ] Streaming simulation produces incremental text updates
- [ ] Response text contains the submitted prompt (echo verification)

**Test Command:**

```bash
just test-cloud-automation-playwright-mock
```

---

#### M0.E. Electron Host RPC Integration (🚧 PENDING)

**Goal**: Enable `cloud-worker` to spawn and control the Electron app via RPC for browser automation sessions.

**Deliverables:**

- [ ] `electron-app/src/main/automation-rpc.ts`: RPC server over stdio/socket
- [ ] RPC methods:
  - `startSession(provider, profilePath, options) → sessionId`
  - `sendInput(sessionId, event) → void`
  - `closeSession(sessionId) → void`
  - `getSessionStatus(sessionId) → SessionStatus`
- [ ] `cloud-worker` spawns Electron with `--automation-mode` flag
- [ ] Profile isolation: `app.setPath("userData", profilePath)` before window creation
- [ ] Window visibility control via IPC (`show`, `hide`)

**Success Criteria (automated tests):**

- [ ] RPC server starts and responds to ping
- [ ] `startSession` creates hidden BrowserWindow
- [ ] `closeSession` cleanly terminates window
- [ ] Profile path is correctly bound to userData
- [ ] Round-trip latency < 100ms for local socket

**Test Command:**

```bash
just test-rust-single electron_rpc
```

**Integration Test (requires Electron build):**

```bash
cd electron-app && just test-automation-rpc
```

---

### Phase 1: Core Automation Engine

#### M1. Browser Automation Core (✅ COMPLETE)

**Crate**: `crates/cloud-automation-core`

**Delivered:**

- [x] `PlaywrightConfig` with driver command, browser, headless mode, env vars
- [x] `PlaywrightConfig::bundled_driver()` for Electron-based automation
- [x] `LaunchRequest` with selector, profile, start URL, headless flag
- [x] `AutomationSession` with event receiver and completion handle
- [x] `AutomationEvent` enum: Started, AuthStateLoaded, Navigation, Console, DriverEvent, Completed
- [x] `DriverEvent` parsing from NDJSON (started, nav, console, done, custom)
- [x] Auth state persistence (`auth_state.json`)
- [x] Dry-run simulation mode for unit tests

**Key Source Files:**

- `crates/cloud-automation-core/src/lib.rs`

**Verification:**

```bash
just test-rust-single playwright_dry_run
just test-rust-single driver_events_are_parsed
just test-rust-single driver_mock_provider_streams
```

---

#### M1.5. Mock Provider Website (✅ COMPLETE)

**Location**: `tests/tools/mock-cloud-agent-service/`

**Delivered:**

- [x] Mock server with Codex, Copilot, Cursor, Jules pages
- [x] Each page has form, submit button, streaming simulation, result display
- [x] `playwright-mock.ts` harness drives Electron against mock pages
- [x] Integration test: `driver_launches_bundled_playwright_against_mock_site`

**Test Command:**

```bash
just test-cloud-automation-playwright-mock
```

---

### Phase 2: Service Adapters

Each service adapter is tracked in its own status file under `specs/Cloud-Providers/`. This allows parallel development and independent testing.

#### M2.0. Generic Chat Automation (🚧 PENDING)

**Goal**: Implement chat automation for the regular ChatGPT interface to support research workflows in [Long-Horizon Task Execution](../../../specs/Long-Horizon-Task-Execution.md).

**Use Case**: The research agent in Long-Horizon Task Execution uses `chatgpt_deep_research` to query external AI for solutions when the implementation agent is stuck. This requires automating the regular ChatGPT chat interface (not Codex).

**Deliverables:**

- [ ] `ChatGptChatAdapter` implementing `ChatInterface` trait
- [ ] Selectors for ChatGPT chat interface:
  - Input: `[data-testid="prompt-textarea"]` or `#prompt-textarea`
  - Submit: `[data-testid="send-button"]`
  - Response: `.markdown` or `[data-message-author-role="assistant"]`
  - Streaming: `[data-testid="stop-button"]` (visible while generating)
- [ ] `ah chat submit` CLI command (see [CLI Commands](#cli-commands))
- [ ] Response extraction with markdown preservation
- [ ] Timeout handling for long responses

**Mock Test:**

- [ ] Update mock site with `/chat/chatgpt` endpoint
- [ ] Playwright test submits prompt, waits for streaming complete, extracts response

**Success Criteria (automated tests):**

- [ ] Mock chat page works with ChatGPT selectors
- [ ] `ChatGptChatAdapter` passes interface tests
- [ ] Response text is correctly extracted from mock

**See**: [ChatGPT.design.md](../../../electron-app/src/main/browser-automation/adapters/docs/ChatGPT.design.md) for full details.

---

#### Coding Agent Adapters

Each coding agent adapter is documented in its respective status file under `specs/Cloud-Providers/`:

- **OpenAI Codex**: [Codex.status.md](Cloud-Providers/Codex.md) — workspace/branch selection, "Code" button, task streaming
- **Claude Code for Web**: [Claude-Code-Web.status.md](Cloud-Providers/Claude-Code-Web.md) — claude.ai/code interface, task assignment, PR creation
- **Google Jules**: [Jules.status.md](Cloud-Providers/Jules.md) — jules.google, async execution, GitHub integration
- **GitHub Copilot**: [Copilot.status.md](Cloud-Providers/Copilot.md) — copilot.github.com, agent mode, issue assignment
- **Cursor Web**: [Cursor.status.md](Cloud-Providers/Cursor.md) — cursor.com/agents, background tasks, Slack integration

---

### Phase 3: CLI Integration

#### M3. CLI Commands and Monitoring (🚧 PENDING)

**Goal**: Integrate cloud automation into the AH CLI with commands for task submission, monitoring, and chat interaction.

##### CLI Commands

**Cloud Task Commands** (from [CLI.md](../../../specs/CLI.md)):

```
ah task --agent cloud-codex|cloud-copilot|cloud-cursor|cloud-jules
        --workspace <NAME>
        --browser-profile <PROFILE>
        [--chatgpt-username <EMAIL>]  # Codex only
        <TASK_DESCRIPTION>

DESCRIPTION
  Submit a task to a cloud coding agent. Returns a task ID for monitoring.

OPTIONS
  --agent <TYPE>           Cloud agent type (required)
  --workspace <NAME>       Workspace/repository name
  --browser-profile <NAME> Agent browser profile for authentication
  --chatgpt-username <EMAIL> Filter profiles by ChatGPT username (Codex only)
  --branch <NAME>          Target branch (optional)
```

```
ah agent follow-cloud-task <TASK_ID>
        [--browser-profile <NAME>]
        [--refresh-interval <SEC>]
        [--output-format text|json]

DESCRIPTION
  Monitor a cloud agent task by translating live browser output to terminal.

OPTIONS
  --browser-profile <NAME>     Browser profile for monitoring context
  --refresh-interval <SEC>     Output refresh interval (default: 5)
  --output-format <FORMAT>     Display format (default: text)
```

**Chat Commands** (NEW for research integration):

```
ah chat submit --service chatgpt|gemini|grok|claude
               --browser-profile <PROFILE>
               [--timeout <SEC>]
               <PROMPT>

DESCRIPTION
  Submit a prompt to a chat AI service and return the response.
  Used by the research agent in Long-Horizon Task Execution.

OPTIONS
  --service <NAME>         Chat service (required)
  --browser-profile <NAME> Browser profile for authentication
  --timeout <SEC>          Response timeout (default: 120)
  --stream                 Stream response tokens as they arrive
```

```
ah agent ask-expert [--service chatgpt|gemini]
                    [--browser-profile <PROFILE>]

DESCRIPTION
  Submit a research brief via stdin and return expert feedback on stdout.
  Reads the research brief from stdin, submits to the specified service,
  and outputs the response to stdout.
```

##### Configuration Keys

From [Configuration.md](../../../specs/Configuration.md):

```toml
[cloud_automation]
browser-automation = true              # Enable/disable browser automation
browser-profile = "default"            # Default browser profile name
chatgpt-username = "user@example.com"  # Default ChatGPT username for Codex

[cloud_automation.workspaces]
codex-workspace = "main"               # Default Codex workspace
copilot-workspace = "main"             # Default Copilot workspace
cursor-workspace = "main"              # Default Cursor workspace
jules-workspace = "main"               # Default Jules workspace

[research]
external_targets = ["web_search", "chatgpt_deep_research"]
browser_profile = "research-agent"     # Profile for research queries
timeout = "30m"
```

##### Environment Variables

| Variable                | Description                                    |
| ----------------------- | ---------------------------------------------- |
| `AH_BROWSER_AUTOMATION` | Enable/disable browser automation (true/false) |
| `AH_BROWSER_PROFILE`    | Override default browser profile               |
| `AH_CHATGPT_USERNAME`   | Default ChatGPT username for profile discovery |

**Deliverables:**

- [ ] `ah task --agent cloud-*` command implementation
- [ ] `ah agent follow-cloud-task` command implementation
- [ ] `ah chat submit` command implementation
- [ ] `ah agent ask-expert` command implementation
- [ ] Configuration loading from `ah.toml`
- [ ] TUI integration for cloud task progress

**Success Criteria (automated tests):**

- [ ] CLI commands parse arguments correctly
- [ ] `--help` output matches specification
- [ ] Mock mode works without Electron for unit tests
- [ ] Config file overrides environment variables

**Test Command:**

```bash
just test-rust-single cli_cloud_task
just test-rust-single cli_chat_submit
```

---

### Phase 4: Hardening

#### M4. Advanced Features (🚧 PENDING)

**Goal**: Production-ready browser automation with anti-detection, retry logic, and performance optimization.

**Deliverables:**

- [ ] Retry logic for transient failures (network, timeout, rate limit)
- [ ] Anti-detection measures:
  - Electron-specific UA/UA-CH header normalization
  - Window sizing variation
  - Feature flag masking
  - Human-like input timing
- [ ] Error recovery for authentication failures
- [ ] Performance monitoring and optimization
- [ ] Resource usage limits (concurrent sessions, memory)

**Success Criteria (automated tests):**

- [ ] Retry logic handles simulated network failures
- [ ] Headers match expected fingerprint
- [ ] Resource limits are enforced
- [ ] Performance metrics are collected

---

### Integration with Long-Horizon Task Execution

This infrastructure supports the research integration described in [Long-Horizon Task Execution](../../../specs/Long-Horizon-Task-Execution.md):

**Research Agent Flow:**

1. Implementation agent gets stuck on a technical challenge
2. Coordinator detects abandonment and prepares research brief
3. Research agent invokes `ah agent ask-expert` with the brief
4. `ask-expert` uses browser automation to submit the brief to ChatGPT/Gemini
5. Response is captured and returned to the research agent
6. Research agent forks the session and injects helpful feedback

**Configuration in `ah.toml`:**

```toml
[research]
enabled = true
trigger_after_revisions = 2
agent_model = "sonnet"
external_targets = ["web_search", "chatgpt_deep_research"]
browser_profile = "research-agent"
timeout = "30m"
```

---

### Test Strategy

#### Unit Tests (no external dependencies)

- Profile resolution, metadata validation, discovery
- Adapter detection, selector validation, event parsing
- CLI argument parsing, config loading

#### Mock Integration Tests (deterministic, CI-safe)

- Playwright against mock provider site
- Full automation flow with simulated responses
- Streaming event verification

#### Live Integration Tests (optional, feature-flagged)

- Real provider automation with manual profiles
- Skipped in CI, enabled locally with `--features live-tests`

#### Test Commands

```bash
# All Rust tests (unit + mock integration)
just test-rust

# Single test
just test-rust-single <test_name>

# Playwright mock tests
just test-cloud-automation-playwright-mock

# Lint and format
just lint-rust
prek run --all-files
```

---

### Status Tracking

| Milestone             | Status      | Last Updated |
| --------------------- | ----------- | ------------ |
| M0                    | ✅ Complete | 2025-12-06   |
| M0.MCP                | ✅ Complete | 2026-01-21   |
| M0.L                  | ✅ Complete | 2026-01-23   |
| M0.V                  | ✅ Complete | 2026-01-23   |
| M0.1                  | ✅ Complete | 2026-01-22   |
| M0.2                  | ✅ Complete | 2026-01-22   |
| M0.E                  | ✅ Complete | 2026-01-22   |
| M1                    | ✅ Complete | 2025-12-06   |
| M1.5                  | ✅ Complete | 2025-12-06   |
| M-ChatGPT-0–10        | ✅ Complete | 2026-01-22   |
| M-Claude-0–11         | ✅ Complete | 2026-01-22   |
| M-Gemini-0–9          | ✅ Complete | 2026-01-22   |
| M-Grok-0–10           | ✅ Complete | 2026-01-22   |
| M-DeepSeek-0–8        | ✅ Complete | 2026-01-26   |
| M-Kimi-0–8            | ✅ Complete | 2026-01-26   |
| M-ChatZAI-0–8         | ✅ Complete | 2026-01-26   |
| M-Export-0            | ✅ Complete | 2026-01-24   |
| M-Export-1            | ✅ Complete | 2026-01-24   |
| M-Export-2            | ✅ Complete | 2026-01-24   |
| M-Export-3            | ✅ Complete | 2026-01-24   |
| M-Export-4            | ✅ Complete | 2026-01-25   |
| M-Export-5–7          | 🚧 Pending  | —            |
| M-Export-Mail-0–3     | ✅ Complete | 2026-01-25   |
| M-Export-Mail-4–6     | ✅ Complete | 2026-01-26   |
| M-Export-Incr-0–3     | ✅ Complete | 2026-01-26   |
| M-Export-Files-0–3    | ✅ Complete | 2026-01-26   |
| M-Export-Canvas-0–3   | ✅ Complete | 2026-01-26   |
| M-Export-Thoughts-0–3 | ✅ Complete | 2026-01-26   |
| M-Export-Branches-0–3 | ✅ Complete | 2026-01-26   |
| M2.C1–C2, C4          | 🚧 Pending  | —            |
| M2.C3                 | ✅ Complete | 2026-01-26   |
| M2.C5                 | ✅ Complete | 2026-01-26   |
| M-Live-0              | ✅ Complete | 2026-01-26   |
| M-Live-ChatGPT        | ✅ Complete | 2026-01-26   |
| M-Live-Claude         | ✅ Complete | 2026-01-26   |
| M-Live-Gemini         | ✅ Complete | 2026-01-26   |
| M-Live-Grok           | ✅ Complete | 2026-01-26   |
| M-Live-DeepSeek       | ✅ Complete | 2026-01-26   |
| M-Live-Kimi           | ✅ Complete | 2026-01-26   |
| M-Live-ChatZAI        | ✅ Complete | 2026-01-26   |
| M3                    | ✅ Complete | 2026-01-26   |
| M4                    | 🚧 Pending  | —            |

---

### References

- [Agent-Browser-Profiles.md](../../../specs/Agent-Browsers/Agent-Browser-Profiles.md) — Profile specification
- [CLI.md](../../../specs/CLI.md) — Cloud agent command specifications
- [Configuration.md](../../../specs/Configuration.md) — Configuration keys and environment variables
- [Long-Horizon-Task-Execution.md](../../../specs/Long-Horizon-Task-Execution.md) — Research integration requirements
- [Agent-Harbor-GUI.status.md](Agent-Harbor-GUI.md) — Electron app development status

**External References (services):**

- [OpenAI Codex](https://openai.com/codex/) — Cloud coding agent on ChatGPT
- [Claude Code for Web](https://www.anthropic.com/claude-code) — Anthropic's async coding agent
- [Google Jules](https://jules.google/) — Google's autonomous coding agent
- [GitHub Copilot](https://github.com/features/copilot) — Agent mode and coding agent
- [Cursor Agents](https://cursor.com/agents) — Web app for background coding agents
- [Gemini Code Assist](https://codeassist.google/) — Google's AI coding assistant
- [Grok](https://x.ai/news/grok-4) — xAI's coding and chat AI


---

Archived milestone status record. See the [Org successor](../../../milestones/2026-11-19-Cloud-Sessions.milestones.org) and the [migration inventory](README.md).
