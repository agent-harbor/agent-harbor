# AI Chat Services Feature Matrix

**Purpose**: Document features available in each AI chat service, distinguishing between:

- Features that can be **enabled when starting a chat** (toggles, modes)
- Features that produce **extractable data from existing chats** (thinking traces, artifacts, attachments)
- Implementation constraints and service-specific quirks

**Last Updated**: 2026-12-02 (section 0; sections 1 onward date from 2026-01-25)

Which features an adapter supports is declared by the adapter itself: its supported-feature list in the Electron code, and the Supported Features table of each adapter design in this directory (`*-Adapter.md`). This matrix describes how each service exposes a feature; where it and an adapter's declaration disagree, the declaration governs and this matrix is corrected.

---

## Feature Categories

### 0. `ah ask` reasoning and research controls as observed on 2026-12-02

Live probes with the managed profiles (details and selectors in each historical `*.design.md`, section
"Live UI state (observed 2026-12-02)"). This supersedes rows 1 and 2 below for the four
browser-automated services where they disagree.

| Service     | Reasoning control                                                                                                                                     | `--deep-think` maps to                                                                                                                | Deep research entry                                                                                                                                                                                            | Temporary / incognito chat                  |
| ----------- | ----------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------- |
| **ChatGPT** | Power slider in the "Select ChatGPT model" menu, 5 steps, top step "Pro" (Pro, Business, Enterprise plans; not Free, Go, Plus)                        | "Pro"; when the account has no Pro step right now, the highest step offered, reported (`not_offered` by plan, else `quota_exhausted`) | "+" (`Add files and more`) › "Deep research" inserts a `$deep-research` app mention; the report appears in the "Deep research" app iframe after "Research completed in …"; **not offered in a temporary chat** | `/?temporary-chat=true`                     |
| **Claude**  | Model menu › "Effort": Low · Medium · High · Extra · Max                                                                                              | Effort "Max" (model unchanged)                                                                                                        | "+" › `menuitemcheckbox` "Research"                                                                                                                                                                            | `/new?incognito`                            |
| **Gemini**  | Mode picker: Auto · Everyday help (4 Hydrogen) · Deeper analysis (4 Neon) · Code & complex work (4 Carbon), plus "Thinking level" Low · Medium · High | **Deep Think is gone from the picker**: "Deeper analysis" + Thinking level "High", reported as `superseded`                           | "Upload & tools" › "More tools" › "Deep research", then "Start research" on the proposed plan; the report opens in `deep-research-immersive-panel`                                                             | none wired                                  |
| **Grok**    | Model menu: Auto · Fast · Expert · Heavy · Build (no Think toggle)                                                                                    | "Heavy" (Expert when unavailable, reported)                                                                                           | **No DeepSearch toggle**; the Heavy model is used, reported                                                                                                                                                    | "Switch to Private Chat" button (not wired) |

Every substitution is reported in the `ah ask` result header, e.g.
`[Chatgpt] (Extra High (Pro unavailable: quota_exhausted), 41.2s)`, and recorded in the
profile's `capabilities.json` with a cooldown (specs/Agent-Browsers/Agent-Browser-Profiles.md,
"Account capabilities").

### 1. Thinking/Reasoning Modes

Shows the AI's internal reasoning process, either inline or in a separate section.

| Service      | Mode Name         | Enable Method                                   | Extraction from Existing          | Remarks                                                                        |
| ------------ | ----------------- | ----------------------------------------------- | --------------------------------- | ------------------------------------------------------------------------------ |
| **ChatGPT**  | ❌ None           | N/A                                             | N/A                               | No native thinking mode in standard ChatGPT                                    |
| **Claude**   | Extended Thinking | Toggle before send                              | ✅ Extractable                    | Appears as collapsible section above response; "Thinking for X seconds" header |
| **Gemini**   | Deep Think        | Model selector (Gemini 2.0 Flash Thinking)      | ✅ Extractable                    | Separate model, not a toggle; thinking shown in expandable section             |
| **Gemini**   | Deep Research     | Model selector (Gemini 2.0 Flash Deep Research) | ✅ Extractable with research plan | Multi-step research with plan + sources + final report                         |
| **Grok**     | Think Mode        | Toggle before send                              | ✅ Extractable                    | Shows reasoning steps; toggle labeled "Think Mode" or "Think Deeper"           |
| **DeepSeek** | DeepThink         | Toggle before send                              | ✅ Extractable                    | Two-part response: collapsible "Thought for X seconds" + main answer           |
| **ChatZAI**  | Deep Think        | Toggle before send                              | ✅ Extractable                    | "Thought Process" button expands reasoning section                             |
| **Kimi**     | K2 Thinking       | Model selector                                  | ✅ Extractable                    | Separate model (not a toggle); reasoning shown inline or collapsible           |

**Implementation Notes**:

- **Collapsible sections**: DeepSeek, ChatZAI, and potentially Claude/Grok have collapsible thinking - need to detect expanded/collapsed state
- **Duration tracking**: DeepSeek shows "Thought for X seconds" - valuable metadata to extract
- **Model vs Toggle**: Gemini Deep Think and Kimi K2 Thinking are separate models, not toggles on the base model
- **Extraction challenge**: Must distinguish between thinking that was auto-generated vs. thinking that's part of the response text

---

### 2. Deep Research / Multi-Step Research

Autonomous multi-step research workflows that plan, execute, and synthesize findings from multiple sources.

| Service      | Feature Name  | Enable Method                                   | Research Process             | Output Format                       | Extraction                 | Remarks                                                    |
| ------------ | ------------- | ----------------------------------------------- | ---------------------------- | ----------------------------------- | -------------------------- | ---------------------------------------------------------- |
| **ChatGPT**  | Deep Research | "Deep research" in the composer's tools menu    | Multi-step with source panel | Research report with citations      | ✅ Required                | Plus/Pro; runs for minutes before the report appears       |
| **Claude**   | ❌ None       | N/A                                             | N/A                          | N/A                                 | N/A                        | No dedicated research mode (can approximate with Projects) |
| **Gemini**   | Deep Research | Model selector (Gemini 2.0 Flash Deep Research) | **4-phase autonomous loop**  | Comprehensive report with citations | ✅ **Critical**            | Most sophisticated research agent                          |
| **Grok**     | DeepSearch    | Model selector (Grok 2 + DeepSearch)            | Multi-step with source panel | Structured research report          | ✅ Required                | Similar to Gemini Deep Research                            |
| **DeepSeek** | ❌ None       | N/A                                             | N/A                          | N/A                                 | N/A                        | Has Search toggle but not multi-step research              |
| **ChatZAI**  | Deep Research | Special mode                                    | Unknown process              | Unknown format                      | ⚠️ **Needs investigation** | Listed as special mode; unclear if multi-step              |
| **Kimi**     | Researcher    | Special mode                                    | Unknown process              | Unknown format                      | ⚠️ **Needs investigation** | Listed as special mode; may be similar to Gemini           |

**Gemini Deep Research - Detailed Process**:

Powered by Gemini 3 Pro, Deep Research uses a **multi-stage agentic workflow** that mirrors human research:

1. **Planning Phase**:
   - User enters research question
   - AI analyzes question and creates structured research plan with subtopics
   - User reviews and can modify plan before execution
   - Plan shows which sub-tasks can run in parallel vs. sequentially

2. **Research Execution** (Autonomous Loop):
   - Iteratively formulates search queries based on current knowledge
   - Reads search results and identifies knowledge gaps
   - Refines queries and searches again (multiple iterations)
   - Uses web search and browsing tools at each step
   - Continuously reasons over information to decide next move

3. **Tool Usage**:
   - Search and web browsing to fetch information
   - Reads and analyzes content from multiple sources
   - Decides autonomously when to stop researching

4. **Synthesis**:
   - Critically evaluates gathered information
   - Identifies key themes and inconsistencies
   - Structures findings into logical, informative report
   - Performs multiple passes of self-critique for clarity
   - Generates comprehensive report with citations
   - Can export to Google Docs

**Grok DeepSearch**:

- Similar multi-step research with structured source panel
- Shows research progress and sources discovered
- Produces cited report with findings

**Implementation Notes**:

- **Gemini Deep Research**: **Highest extraction priority** - captures full research plan + intermediate steps + final report
- **Research plan preservation**: Must extract initial plan and modifications made by user
- **Intermediate steps**: Capture search queries, sources visited, knowledge gaps identified
- **Final report structure**: Includes sections, citations, key findings
- **Export format**: Research plan as separate metadata; report as primary content; sources as X-Sources header
- **ChatZAI/Kimi Research modes**: Need to test whether they produce similar multi-step outputs or just enhanced prompting

**Sources**:

- [Gemini Deep Research Overview](https://gemini.google/overview/deep-research/)
- [Gemini Deep Research API Documentation](https://ai.google.dev/gemini-api/docs/deep-research)
- [Google Gemini Deep Research Guide 2025](https://www.digitalapplied.com/blog/google-gemini-deep-research-guide)
- [Try Deep Research in Gemini](https://blog.google/products/gemini/google-gemini-deep-research/)

---

### 3. Agent Mode / Autonomous Task Execution

Agentic capabilities where AI autonomously executes complex, multi-step tasks by interacting with websites and tools.

| Service      | Feature Name         | Availability            | Capabilities                                                    | Control Mechanism                       | Extraction                 | Remarks                                        |
| ------------ | -------------------- | ----------------------- | --------------------------------------------------------------- | --------------------------------------- | -------------------------- | ---------------------------------------------- |
| **ChatGPT**  | Agent Mode           | Pro, Plus, Team (2025+) | **Computer control**: Browse web, click, type, navigate         | Permission requests + live activity log | ✅ **Critical**            | Most advanced agent capabilities               |
| **Claude**   | CoWork               | Announced Jan 2026      | Computer control, Excel file generation, multi-sheet management | Permission-based                        | ⚠️ **Not released yet**    | Virtual AI "coworker"                          |
| **Gemini**   | Agent Mode (Mariner) | In Gemini app           | Goal-oriented task execution                                    | Unknown                                 | ⚠️ **Needs investigation** | "Assign a goal and watch Mariner carry it out" |
| **Grok**     | ❌ None              | N/A                     | N/A                                                             | N/A                                     | N/A                        | No dedicated agent mode                        |
| **DeepSeek** | ❌ None              | N/A                     | N/A                                                             | N/A                                     | N/A                        | No dedicated agent mode                        |
| **ChatZAI**  | ❌ None              | N/A                     | N/A                                                             | N/A                                     | N/A                        | No dedicated agent mode                        |
| **Kimi**     | ❌ None              | N/A                     | N/A                                                             | N/A                                     | N/A                        | No dedicated agent mode                        |

**ChatGPT Agent Mode - Detailed Capabilities**:

Launched in 2025 for Pro, Plus, and Team users. Activated via tools dropdown → "agent mode" in any conversation.

**Example tasks**:

- "Look at my calendar and brief me on upcoming client meetings based on recent news"
- "Plan and buy ingredients to make Japanese breakfast for four"
- "Analyze three competitors and create a slide deck"
- "Build financial models, compare travel options, create executive dashboards"

**How it works**:

- Executes complex, multi-step tasks **autonomously**
- Actively engages with websites: clicking, typing, navigating
- Completes real-world tasks without constant guidance
- Users maintain control through **permission requests**
- **Live activity log** shows AI's actions in real-time

**Claude CoWork** (Announced January 2026):

- Vision of virtual AI "coworker" handling tasks on your computer
- Can generate entire Excel files, manage multiple sheets
- Formats investor-grade dashboards without supervision
- Claude 4.5 leads in precision for data-driven tasks

**Gemini Agent Mode (Mariner)**:

- Available in Gemini app
- Example: "Find me an apartment in Austin under $2,000/month with 2 bedrooms, and schedule viewings"
- Switches from conversational AI to goal-oriented task execution

**Implementation Notes**:

- **ChatGPT Agent Mode**: **Highest extraction priority** - must capture:
  - Initial task/goal description
  - Permission requests and approvals
  - Activity log (sequence of actions taken)
  - Intermediate results and decisions
  - Final outcome/deliverables
- **Activity log format**: Timestamped sequence of actions (navigate to URL, click element, type text, etc.)
- **Permission structure**: Which actions required user approval vs. auto-approved
- **Deliverables**: Files generated, data collected, tasks completed
- **Claude CoWork**: Monitor for release and test extraction requirements
- **Gemini Mariner**: Test whether agent sessions are stored/exportable
- **Export format**: Agent task as separate message type with structured metadata for planning + execution + results

**Sources**:

- [Introducing ChatGPT agent](https://openai.com/index/introducing-chatgpt-agent/)
- [ChatGPT Agent Mode: 8 Practical Use Cases](https://www.geeky-gadgets.com/chatgpt-agent-setup-2026/)
- [ChatGPT Agent Mode Explained 2026](https://testplanet.com/en/chatgpt-agent-mode-explained-inside-the-future-of-work/)
- [Google Gemini Code Assist Agent Mode Guide](https://www.digitalapplied.com/blog/google-gemini-code-assist-agent-mode-guide)

---

### 4. Canvas / Artifacts

Secondary content rendering for code, documents, or diagrams.

| Service      | Feature Name | Trigger Method                 | Content Types                                  | Extraction  | Remarks                                                                          |
| ------------ | ------------ | ------------------------------ | ---------------------------------------------- | ----------- | -------------------------------------------------------------------------------- |
| **ChatGPT**  | Canvas       | Automatic (code/docs requests) | Code, documents, diagrams                      | ✅ Required | Opens in side panel; can be edited separately from chat                          |
| **Claude**   | Artifacts    | Automatic (code/docs requests) | Code, documents, diagrams, React apps, Mermaid | ✅ Required | Similar to Canvas; versioned artifacts with edit history                         |
| **Gemini**   | Canvas       | Automatic (code/docs requests) | Code, documents                                | ✅ Required | Similar to ChatGPT Canvas                                                        |
| **Grok**     | ❌ None      | N/A                            | N/A                                            | N/A         | No separate canvas/artifact feature                                              |
| **DeepSeek** | ❌ None      | N/A                            | N/A                                            | N/A         | Code appears inline in markdown                                                  |
| **ChatZAI**  | ❌ None      | N/A                            | N/A                                            | N/A         | Code appears inline in markdown                                                  |
| **Kimi**     | ❌ None      | N/A                            | N/A                                            | N/A         | Code appears inline in markdown; has "Kimi Code" mode (unclear if artifact-like) |

**Implementation Notes**:

- **Detection**: Canvas/Artifacts appear when AI generates code or structured documents
- **Versioning**: Claude Artifacts and ChatGPT Canvas support editing → need to export version history
- **Export format**: Should export artifacts as separate files with references in message metadata
- **Kimi Code**: Investigate whether "Kimi Code" mode creates artifact-like structures or just special prompting

---

### 5. File Attachments

Upload files to provide context; download files from responses.

| Service      | Upload Support | Max Files    | Max Size           | Download from Response | Supported Formats        | Remarks                                                 |
| ------------ | -------------- | ------------ | ------------------ | ---------------------- | ------------------------ | ------------------------------------------------------- |
| **ChatGPT**  | ✅             | Unknown      | Unknown            | ✅ (if AI generates)   | Images, PDFs, docs, code | "Add files and more" button                             |
| **Claude**   | ✅             | 5 files      | 10 MB each         | ✅ (if AI generates)   | Images, PDFs, docs, code | Well-documented in UI                                   |
| **Gemini**   | ✅             | Unknown      | Unknown            | ✅ (if AI generates)   | Images, PDFs, docs, code | Google Drive integration                                |
| **Grok**     | ✅             | Unknown      | Unknown            | ✅ (if AI generates)   | Images, PDFs, docs       | X.com integration for images                            |
| **DeepSeek** | ✅             | Unknown      | Unknown            | ✅ (if AI generates)   | Images, PDFs, docs, code | Upload button visible in compose area                   |
| **ChatZAI**  | ✅             | **10 files** | **50 MB per file** | ✅ (if AI generates)   | Images, PDFs, docs, code | Limits documented in UI                                 |
| **Kimi**     | ✅             | Unknown      | Unknown            | ✅ (if AI generates)   | Images, PDFs, docs       | "Add files & photos" button; supports document analysis |

**Implementation Notes**:

- **User uploads**: Must extract file references and download files
- **AI-generated files**: Some responses include downloadable files (e.g., code archives, diagrams)
- **Storage structure**: Store in `attachments/` subdirectory with original filenames
- **Metadata**: Record filename, size, MIME type, upload timestamp in message metadata
- **ChatZAI limits**: Only service with documented limits (10 files, 50 MB each)

---

### 6. Message Editing & Branching

Edit previous messages to create alternate conversation branches.

| Service      | Edit Support | Scope                 | Branch Creation   | Branch Navigation | Remarks                                                        |
| ------------ | ------------ | --------------------- | ----------------- | ----------------- | -------------------------------------------------------------- |
| **ChatGPT**  | ✅           | **Any message**       | Automatic on edit | Prev/Next arrows  | Full branching; can navigate all branches                      |
| **Claude**   | ✅           | **Any message**       | Automatic on edit | Prev/Next arrows  | Full branching; similar to ChatGPT                             |
| **Gemini**   | ✅           | **Last message only** | Automatic on edit | Prev/Next arrows  | **Limited**: Can only edit the most recent user message        |
| **Grok**     | ✅           | **Any message**       | Automatic on edit | Prev/Next arrows  | Full branching; similar to ChatGPT                             |
| **DeepSeek** | ❓           | Unknown               | Unknown           | Unknown           | **Needs investigation**                                        |
| **ChatZAI**  | ❓           | Unknown               | Unknown           | Unknown           | **Needs investigation**                                        |
| **Kimi**     | ✅           | Observed              | Unknown           | Unknown           | Edit button visible; **needs testing** for scope and branching |

**Implementation Notes**:

- **Gemini constraint**: Only last message editable - **critical limitation** for export
- **Branch detection**: Look for "previous/next" navigation buttons in message UI
- **Export format**: Use email threading model (In-Reply-To, References headers) to represent branches
- **Branch metadata**: Track which messages are siblings (alternate responses to same prompt)
- **DeepSeek/ChatZAI**: Need to test editing behavior during next exploration session

---

### 7. Web Search Integration

AI can search the web and cite sources.

| Service      | Search Feature | Enable Method                        | Source Citations       | Extraction  | Remarks                                                        |
| ------------ | -------------- | ------------------------------------ | ---------------------- | ----------- | -------------------------------------------------------------- |
| **ChatGPT**  | Search         | "Search" toggle before send          | ✅ Inline source links | ✅ Required | Free tier included                                             |
| **Claude**   | Web search     | Toggle before send                   | ✅ Inline citations    | ✅ Required | Free tier included                                             |
| **Gemini**   | ✅ Built-in    | Automatic                            | ✅ Numbered citations  | ✅ Required | Always enabled; shows sources at bottom                        |
| **Grok**     | DeepSearch     | Model selector (Grok 2 + DeepSearch) | ✅ Structured sources  | ✅ Required | Multi-step research with source panel                          |
| **DeepSeek** | Search         | Toggle before send                   | ✅ (format unclear)    | ✅ Required | "Search" toggle in compose area                                |
| **ChatZAI**  | Search         | Toggle before send (Single/Advanced) | ✅ (format unclear)    | ✅ Required | Two modes: Single search, Advanced search                      |
| **Kimi**     | Web Search     | Toggle before send                   | ✅ (format unclear)    | ✅ Required | Integrated search capability; up to 200k context for web pages |

**Implementation Notes**:

- **Source format**: Gemini uses numbered citations `[1][2]`; Grok shows structured source cards
- **Extraction**: Sources should be exported as separate metadata (X-Sources header in Maildir)
- **Kimi specialty**: Long-context (200k tokens) for analyzing entire web pages
- **DeepSeek/ChatZAI/Kimi**: Format of citations needs investigation during extraction

---

### 8. Bulk Export / Data Download

Service-provided export features.

| Service      | Export Feature      | Location        | Format                 | Scope         | Remarks                                |
| ------------ | ------------------- | --------------- | ---------------------- | ------------- | -------------------------------------- |
| **ChatGPT**  | Share               | Per-chat menu   | Public link            | Single chat   | No bulk export in free tier            |
| **Claude**   | Data Export         | Settings > Data | JSON (via API request) | All chats     | Requests download link via email       |
| **Gemini**   | ❓ Unknown          | Unknown         | Unknown                | Unknown       | **Needs investigation**                |
| **Grok**     | ❓ Unknown          | Unknown         | Unknown                | Unknown       | **Needs investigation**                |
| **DeepSeek** | Export Data         | Settings > Data | Unknown format         | Unknown scope | **Needs investigation** of format      |
| **ChatZAI**  | Export Conversation | Chat menu       | Unknown format         | Single chat   | **Needs investigation** of format      |
| **Kimi**     | ❌ Not found        | N/A             | N/A                    | N/A           | No export feature observed in Settings |

**Implementation Notes**:

- **Claude's approach**: Best reference for what a complete export should contain
- **Browser automation advantage**: Can export services that don't provide bulk export (Kimi)
- **Format investigation**: Need to trigger DeepSeek/ChatZAI export to see output format

---

### 9. Connectors / MCP Servers / External Tool Integration

User-configured integrations that connect AI assistants to external data sources, tools, and services. Configuration is out of scope; enabling/disabling per conversation is in scope.

| Service      | Feature Name                    | Architecture                           | Total Available                           | Per-Conversation Enable       | Auto-Selection         | Remarks                                                       |
| ------------ | ------------------------------- | -------------------------------------- | ----------------------------------------- | ----------------------------- | ---------------------- | ------------------------------------------------------------- |
| **ChatGPT**  | Apps (formerly Connectors)      | Renamed Dec 2025                       | Unknown (many)                            | @-mention OR auto-enabled     | ✅ **Auto-decides**    | ChatGPT can automatically pick relevant app based on question |
| **Claude**   | MCP Servers                     | Model Context Protocol (open standard) | **1200+ servers**                         | Configured in settings        | ⚠️ Unknown             | Tool Search loads on-demand (46.9% token reduction)           |
| **Gemini**   | Extensions (Google Workspace)   | Google Workspace integration           | Gmail, Drive, Docs, Calendar, Keep, Tasks | **Explicit mention required** | ❌ Manual per new chat | Must mention service name in prompt for each new chat         |
| **Grok**     | Agent Tools API                 | xAI Agent Tools                        | X data, web search, code execution, docs  | Via API                       | ⚠️ Unknown in UI       | Free agent tools API for developers                           |
| **DeepSeek** | ❌ None (API integrations only) | Third-party integrations               | N/A                                       | N/A                           | N/A                    | No user-facing connector system                               |
| **ChatZAI**  | ❌ Unknown                      | Unknown                                | Unknown                                   | Unknown                       | Unknown                | **Needs investigation**                                       |
| **Kimi**     | ❌ None (API integrations only) | Third-party integrations               | N/A                                       | N/A                           | N/A                    | No user-facing connector system                               |

**Architecture Details**:

### Claude - Model Context Protocol (MCP)

**What it is**: Open protocol enabling seamless integration between LLM applications and external data sources and tools. MCP is an open standard for connecting AI assistants to systems where data lives.

**How it works**:

- MCP servers are programs that run on your computer
- Each server exposes tools that Claude can use with your approval
- Client (Claude Desktop/Code) connects to configured MCP servers
- Discovers available capabilities at runtime
- Claude requests to use tools with user permission

**Ecosystem**:

- **1200+ pre-built servers** available (as of 2026)
- Popular integrations: Google Drive, Slack, GitHub, Git, Postgres, Puppeteer
- Open source standard - anyone can build MCP servers

**Recent improvements** (2026):

- **Tool Search**: Loads tools on-demand instead of preloading all
- **46.9% reduction** in total agent tokens (51K → 8.5K)
- Only loads relevant tools based on conversation context

**Export implications**:

- Must track which MCP servers were active for the conversation
- Tool calls should include server name and tool name
- Permissions granted/denied should be logged

---

### ChatGPT - Apps (formerly Connectors/Plugins)

**Evolution**:

- Plugins → Connectors → Apps (renamed Dec 17, 2025)
- "Apps" now includes both interactive UI apps and connectors for search/reference

**How it works** (2026):

- **Automatic selection**: ChatGPT can automatically decide when to use apps based on question
- **@-mention activation**: Explicitly ask ChatGPT to use specific app (e.g., "@Google Drive")
- **Tools menu**: Add app from tools dropdown
- No longer need to turn on individual connectors in every new chat

**Per-conversation behavior**:

- Apps persist within a conversation once activated
- Auto-selection happens transparently
- User can explicitly invoke with @-mentions

**Current limitations**:

- Connectors only work at individual level (not yet in Shared Projects)
- Soon to be available in Projects and GPTs

**Export implications**:

- Track which apps were enabled (auto or manual)
- Capture @-mentions that triggered app usage
- Log app invocations and responses

---

### Gemini - Extensions (Google Workspace)

**What it is**: Integration with Google Workspace services (Gmail, Drive, Docs, Calendar, Keep, Tasks)

**How it works**:

- **Admin-configured**: Access controlled by Workspace admin settings (ON by default)
- **Per-conversation activation**: Must explicitly mention service in **each new chat**
- **Follow-ups exempt**: Don't need to re-mention in same conversation
- **Keywords**: Mention "Gmail", "email", "Docs", "documents", "Drive", "PDFs", "events", "Calendar", "to-dos", "Tasks", "notes", "Keep"

**Requirements**:

- Gemini conversation history must be enabled
- Smart features in Gmail must be ON
- Workspace apps feature must be enabled by admin

**General availability**: Gradual rollout started May 13, 2025

**Export implications**:

- Track which Workspace services were mentioned/activated
- First message in chat should show which extensions were enabled
- Extract data/references pulled from Workspace services

---

### Grok - Agent Tools API

**What it is**: xAI's agent tools providing real-time access to X data, web search, code execution

**Available tools**:

- Real-time X data search
- Web search
- Remote code execution
- Document retrieval from uploads
- Custom tools (developer-defined)

**API compatibility**: Compatible with OpenAI and Anthropic SDKs

**Voice Agent API**: Voice agents with tool calling, real-time data search, compatible with OpenAI Realtime API

**Export implications**:

- Unknown if tools are visible/controllable in web UI
- API-level feature may not appear in browser automation
- **Needs investigation** for UI-level tool activation

---

### DeepSeek & Kimi - Integration Approaches

**DeepSeek**:

- No user-facing connector system in chat interface
- Third-party integrations via API (Chatbox, LibreChat, SwiftChat)
- DeepSeek-V3.2 treats "Thinking" as pre-computation before tool calls
- Reasoning about tools (verify syntax, hypothesis, parameters) before execution

**Kimi**:

- No user-facing connector system in chat interface
- Third-party integrations via API
- Kimi K2 Thinking is unified "Thinking Agent" - decides when to reason vs. act
- More fluid tool integration than DeepSeek's strict mode separation

**Export implications**:

- No connector extraction needed for web UI
- If tools are used, they're likely integrated into standard response flow

---

**Implementation Notes**:

**Priority for Export**:

1. **ChatGPT Apps**: **P1** - Auto-selection and @-mentions critical to capture
2. **Claude MCP**: **P1** - Tool calls and permissions essential metadata
3. **Gemini Extensions**: **P2** - Must capture which Workspace services were activated
4. **Grok Tools**: **P3** - May not be visible in UI (API-only?)
5. **DeepSeek/Kimi**: **N/A** - No user-facing connectors

**Detection strategies**:

- **ChatGPT**: Look for @-mentions in user messages; detect app usage in assistant responses
- **Claude**: Check settings for active MCP servers; track tool use approvals in conversation
- **Gemini**: Detect Workspace keyword mentions in first message of chat
- **Grok**: Investigate if tool usage appears in UI

**Metadata to capture**:

```typescript
interface ConnectorUsage {
  connectorName: string; // "Google Drive", "MCP:github", etc.
  activationType: 'auto' | 'mention' | 'manual' | 'configured';
  firstUsedAt: string; // ISO timestamp
  toolCalls?: ToolCall[]; // Specific tool invocations
  permissionsGranted?: string[]; // For MCP servers
}

interface ToolCall {
  toolName: string;
  parameters: Record<string, unknown>;
  result?: unknown;
  timestamp: string;
}
```

**Export format** (Maildir X-headers):

```
X-ChatGPT-Apps: GoogleDrive(auto), Slack(mention)
X-Claude-MCP-Servers: github, postgres, filesystem
X-Gemini-Extensions: Gmail, Calendar, Drive
```

**Sources**:

- [Model Context Protocol Introduction](https://www.anthropic.com/news/model-context-protocol)
- [Connect Claude Code to MCP](https://code.claude.com/docs/en/mcp)
- [Awesome MCP Servers Directory](https://mcp-awesome.com/)
- [ChatGPT Apps Help Center](https://help.openai.com/en/articles/11487775-connectors-in-chatgpt)
- [Connect Google Workspace to Gemini](https://support.google.com/gemini/answer/15229592)
- [Grok Agent Tools API](https://x.ai/news/grok-4-1-fast)

---

### 10. Special Modes / Custom Features

Service-specific features that don't fit other categories.

| Service      | Feature                      | Description                           | Extraction Needed                     |
| ------------ | ---------------------------- | ------------------------------------- | ------------------------------------- |
| **ChatGPT**  | Projects                     | Workspace with files + multiple chats | ✅ (file management, chat grouping)   |
| **ChatGPT**  | GPTs                         | Custom AI assistants                  | ⚠️ (different conversation format?)   |
| **ChatGPT**  | Voice Mode                   | Real-time voice conversation          | ❌ (out of scope)                     |
| **Claude**   | Projects                     | Similar to ChatGPT projects           | ✅ (file management, chat grouping)   |
| **Gemini**   | Google Workspace Integration | Drive, Gmail, Docs access             | ⚠️ (external references)              |
| **Grok**     | X.com Integration            | Tweet context, image access           | ⚠️ (external references)              |
| **DeepSeek** | -                            | No special modes observed             | N/A                                   |
| **ChatZAI**  | AI Slides                    | Generate presentations                | ✅ (artifact-like?)                   |
| **ChatZAI**  | Full-Stack                   | Full-stack development mode           | ⚠️ (different prompting?)             |
| **ChatZAI**  | Magic Design                 | Design mode                           | ⚠️ (different prompting?)             |
| **ChatZAI**  | Write Code                   | Code generation mode                  | ⚠️ (different prompting?)             |
| **Kimi**     | OK Computer                  | Special mode (unclear purpose)        | ⚠️ (needs investigation)              |
| **Kimi**     | Researcher                   | Research mode                         | ✅ (similar to Gemini Deep Research?) |
| **Kimi**     | Slides                       | Presentation generation               | ✅ (artifact-like?)                   |
| **Kimi**     | Kimi Code                    | Code mode                             | ✅ (artifact-like?)                   |

**Implementation Notes**:

- **ChatZAI modes**: Many specialized modes - need to test if they affect message structure
- **Kimi modes**: Similar to ChatZAI - need to test what these modes produce
- **Projects**: Both ChatGPT and Claude have Projects - export should group chats by project
- **GPTs**: Custom assistants may have different conversation schemas

---

### 11. Projects / Workspaces / Chat Organization

Projects allow users to organize related chats into workspaces with shared context, custom instructions, and file libraries.

| Service      | Feature Name        | Native Support        | Create at Chat Start | Move Existing Chats        | Shared Context                                | Chat Grouping                | Remarks                                                                                                                     |
| ------------ | ------------------- | --------------------- | -------------------- | -------------------------- | --------------------------------------------- | ---------------------------- | --------------------------------------------------------------------------------------------------------------------------- |
| **ChatGPT**  | Projects            | ✅ **Yes**            | ✅ Yes               | ✅ **Yes (drag-and-drop)** | Custom instructions + files                   | Multiple chats per project   | Can move chats; available to all users (Free/Plus/Pro/Go)                                                                   |
| **Claude**   | Projects            | ✅ **Yes**            | ✅ Yes               | ✅ **Yes (dropdown menu)** | Custom instructions + files + memory          | Multiple chats per project   | Can move chats to/from/between projects; bulk operations supported; Free: 5 projects, Paid: more                            |
| **Gemini**   | Projects            | ⚠️ **In Development** | ❌ Not yet           | ❌ Not yet                 | Will have files + context                     | Will have multiple chats     | UI fully designed but not released; may launch for Enterprise first; currently only third-party extensions                  |
| **Grok**     | Projects/Workspaces | ✅ **Yes**            | ✅ Yes               | ⚠️ Unknown                 | Custom instructions + files + Collections API | Multiple chats per workspace | Part of Grok Workspace; supports RAG workflows; cloud file integration (Google Drive); Business/Enterprise plans (Dec 2025) |
| **DeepSeek** | -                   | ❌ **No**             | ❌ No                | ❌ No                      | N/A                                           | N/A                          | No native projects; only third-party Chrome extensions available                                                            |
| **ChatZAI**  | -                   | ❌ **No**             | ❌ No                | ❌ No                      | N/A                                           | N/A                          | No native projects; only third-party extensions                                                                             |
| **Kimi**     | -                   | ❌ **No**             | ❌ No                | ❌ No                      | N/A                                           | N/A                          | No native projects; only third-party extensions                                                                             |

**Implementation Notes**:

**Claude Projects** ([Source](https://support.claude.com/en/articles/9519177-how-can-i-create-and-manage-projects)):

- **Moving chats**: Click dropdown arrow next to chat name → "Add to project"
- **Bulk operations**: Move chats in bulk from chat history page
- **Remove/Transfer**: Can remove chats from projects or move between projects
- **Archiving**: Archive completed projects (still accessible, declutters list)
- **Starred chats**: Free tier uses starred chats; paid tier uses Projects
- **Separate memory**: Each project maintains separate memory summary

**ChatGPT Projects** ([Source](https://help.openai.com/en/articles/10169521-using-projects-in-chatgpt)):

- **Moving chats**: Drag-and-drop conversations into project folders
- **Inheritance**: Moved chats inherit project instructions and context (including files)
- **Visibility**: Chats moved to shared projects no longer appear outside the project
- **Sharing**: Project sharing available to all users (Free/Plus/Pro/Go) as of Oct 22, 2025
- **Renaming**: Can rename chat titles when organizing for better discoverability

**Grok Projects/Workspaces** ([Sources](https://www.newoaks.ai/blog/how-to-use-grok-3-creative-projects/), [LinkedIn](https://www.linkedin.com/posts/charliecowan_projects-workspaces-and-gems-in-this-quick-activity-7317832218230312962-bAFy)):

- **Workspaces**: Individual project-specific containers
- **Context isolation**: Each workspace has separate custom instructions, files, conversation history
- **Collections API**: Supports agentic search and RAG workflows (Business/Enterprise)
- **Cloud integration**: Upload/organize files from Google Drive and other cloud services
- **Real-time collaboration**: X platform integration for team collaboration
- **Launch date**: Business/Enterprise plans launched Dec 30, 2025

**Gemini Projects** ([Sources](https://www.gemini.org.in/gemini/2025/12/google-gemini-projects-update), [Android Headlines](https://www.androidheadlines.com/2025/12/google-gemini-projects-tool-feature-organize-chats-files-ai-workspaces.html)):

- **Status**: In development, UI fully designed but not yet released
- **Features (planned)**: File uploads, project-specific context, focused assistant per project
- **Isolation**: Each project will be a dedicated workspace with isolated conversations
- **Pin to sidebar**: Frequent projects can be pinned for fast access
- **Rollout**: May initially be limited to Enterprise customers
- **Workaround**: Third-party Chrome extensions (Fast Folders, Gemini Chat Folders, Gemini Projects) provide folder organization

**DeepSeek/ChatZAI/Kimi** ([Source](https://github.com/deepseek-ai/DeepSeek-R1/issues/535)):

- **Native support**: None - DeepSeek lacks folder organization, making old chat discovery difficult
- **Third-party extensions**: ChatFolders, Pin GPTs, DeepSeekSuper, DeepSeek Pro provide folder/project features
- **Feature request**: Open GitHub issue #535 requesting native project/folder support for DeepSeek

**Export Requirements**:

1. **Project Metadata**:

   ```typescript
   interface ProjectInfo {
     projectId: string;
     projectName: string;
     projectDescription?: string;
     customInstructions?: string;
     createdAt?: string;
     archivedAt?: string; // Claude only
   }
   ```

2. **Chat-to-Project Association**:

   ```typescript
   interface ChatMetadata {
     chatId: string;
     title: string;
     projectId?: string; // null if not in project
     projectName?: string;
     movedToProjectAt?: string; // timestamp when moved (if applicable)
   }
   ```

3. **Export Format** (Maildir X-headers):

   ```
   X-Project-ID: proj_abc123
   X-Project-Name: Research Papers Review
   X-Project-Custom-Instructions: Always cite sources and use academic tone
   X-Moved-To-Project-At: 2026-01-20T15:30:00Z
   ```

4. **Service-Specific Extraction**:
   - **Claude**: Extract from dropdown menu, detect archived state, capture separate memory
   - **ChatGPT**: Extract from folder structure, track shared project status
   - **Grok**: Extract workspace info, Collections API usage, cloud file references
   - **Gemini**: Wait for native release (currently N/A)
   - **DeepSeek/ChatZAI/Kimi**: No extraction needed (no native support)

**Investigation Needed**:

1. **Grok**: Confirm how to detect if chat belongs to project/workspace via UI
2. **Grok**: Test moving chats to/from projects
3. **Claude**: Test bulk move operations and project archiving
4. **ChatGPT**: Test project sharing and inheritance behavior
5. **Gemini**: Monitor for Projects feature rollout and test when available

---

## Service-Specific Quirks & Constraints

### ChatGPT

- **Free tier limitations**: No web search, no image generation in some contexts
- **Projects**: File management + chat grouping - export must preserve project structure
- **Canvas**: Automatically triggers for code/document generation - must detect and export separately
- **Model selector**: Shows "current model is 5.2" - track model version in metadata

### Claude

- **Artifacts versioning**: Edit history tracked - export all versions or latest?
- **Thinking duration**: "Extended Thinking" shows how long it thought - useful metadata
- **Data export**: Official export via Settings > Data - compare with our export format

### Gemini

- **Edit constraint**: **Only last message editable** - limits branching compared to others
- **Always-on search**: Web search always enabled with citations - must extract sources
- **Deep Research**: Multi-step process - export should preserve research plan + steps

### Grok

- **X.com integration**: Can reference tweets, images from X - external URLs to track
- **DeepSearch**: Separate from Think Mode - produces structured research with sources

### DeepSeek

- **Thinking structure**: "Thought for X seconds" + collapsible section - two-part extraction
- **Chat history**: Organized by month (2025-05, 2025-02, etc.) - useful for incremental sync
- **URL pattern**: `/a/chat/s/{uuid}` (unusual `s/` prefix)

### ChatZAI

- **File limits**: Only service with documented limits (10 files, 50 MB each)
- **Many modes**: AI Slides, Full-Stack, Magic Design, Write Code, Deep Research - test impact on export
- **Model versions**: GLM-4.6, GLM-4.7 - track in metadata

### Kimi

- **Long context**: Up to 200k tokens - important for analyzing large documents/web pages
- **Language support**: Chinese/English - selectors may differ by language
- **Model switching**: K2 vs K2 Thinking - separate models, not toggle
- **Special modes**: OK Computer, Researcher, Slides, Kimi Code - unclear what they produce

---

## Export Priority Matrix

Based on feature complexity and user value:

| Feature                             | Priority | Reason                                                       | Implementation Complexity                   |
| ----------------------------------- | -------- | ------------------------------------------------------------ | ------------------------------------------- |
| **Basic message extraction**        | **P0**   | Core functionality                                           | Low-Medium (per-service selectors)          |
| **Projects/chat grouping**          | **P1**   | Organization context; 4 services support; prevents data loss | Low-Medium (extract project metadata)       |
| **Thinking/reasoning traces**       | **P1**   | High value; all new services have it                         | Medium (collapsible sections)               |
| **File attachments (user uploads)** | **P1**   | Common use case; data loss risk                              | Medium (download + storage)                 |
| **Deep Research workflows**         | **P1**   | Gemini: critical; captures multi-step research               | High (plan + steps + report)                |
| **Agent Mode task execution**       | **P1**   | ChatGPT: critical; captures autonomous actions               | High (activity log + permissions + results) |
| **Connectors/MCP servers**          | **P1**   | ChatGPT Apps + Claude MCP essential context                  | Medium (detect activation + track usage)    |
| **Message branches**                | **P2**   | Advanced feature; valuable for research                      | High (threading model)                      |
| **Web search sources**              | **P2**   | Context preservation; citation tracking                      | Medium (structured extraction)              |
| **Canvas/Artifacts**                | **P2**   | Only 3 services; complex extraction                          | High (versioning, separate files)           |
| **File attachments (AI-generated)** | **P3**   | Less common than user uploads                                | Medium (similar to user uploads)            |
| **Special modes metadata**          | **P3**   | Nice-to-have tracking                                        | Low (add mode field to metadata)            |

---

## Investigation Needed

### High Priority

1. **Claude Projects**: Test moving chats to/from/between projects; test bulk operations; verify dropdown menu detection
2. **ChatGPT Projects**: Test drag-and-drop, project inheritance, shared project behavior; verify project assignment
3. **Grok Projects/Workspaces**: Confirm UI detection of project membership; test moving chats; verify Collections API usage indicators
4. **ChatGPT Apps**: Test @-mention activation and auto-selection; verify export captures app usage
5. **Claude MCP**: Configure MCP server and test tool calls; verify permission tracking in UI
6. **Gemini Extensions**: Test Workspace service activation; confirm mention requirement per chat
7. **Gemini Deep Research**: Test full workflow - research plan, intermediate steps, final report format
8. **ChatGPT Agent Mode**: Test task execution - activity log format, permission requests, deliverables
9. **ChatZAI Deep Research**: Determine if multi-step like Gemini or just enhanced prompting
10. **Kimi Researcher Mode**: Test whether similar to Gemini Deep Research
11. **DeepSeek**: Test message editing behavior (scope, branching)
12. **ChatZAI**: Test message editing behavior (scope, branching)
13. **Kimi**: Test message editing scope and branch creation
14. **DeepSeek Export**: Trigger "Export Data" to see format
15. **ChatZAI Export**: Trigger "Export Conversation" to see format

### Medium Priority

16. **Gemini Projects**: Monitor for release; test project creation, chat assignment, file upload, custom instructions when available
17. **Grok Agent Tools**: Investigate if tool usage visible in UI (vs. API-only)
18. **ChatZAI Connectors**: Investigate if connector/plugin system exists
19. **Claude MCP Tool Search**: Test on-demand tool loading behavior
20. **Gemini Agent Mode (Mariner)**: Test task execution and determine if sessions are exportable
21. **Claude CoWork**: Monitor for release and test extraction requirements
22. **Gemini Export**: Check if bulk export exists in settings
23. **Grok Export**: Check if bulk export exists in settings
24. **ChatZAI Special Modes**: Test AI Slides, Full-Stack, etc. for artifact-like output
25. **Kimi Special Modes**: Test Researcher, Slides, Kimi Code for output structure
26. **Kimi Code**: Determine if it creates artifacts or just special prompting

### Low Priority

17. **ChatGPT Canvas versioning**: How many versions are kept?
18. **Claude Artifacts versioning**: How many versions are kept?
19. **Source citation formats**: Detailed structure for DeepSeek/ChatZAI/Kimi search results
20. **Grok DeepSearch**: Compare with Gemini Deep Research - similar multi-step process?

---

## References

- [archived cloud automation record](../../../../../../docs/archive/milestone-status/Cloud-Automation.md) - Overall export architecture
- [Browser-Automation-Development-Guide.md](../../../../../../docs/Browser-Automation-Development-Guide.md) - Exploration workflow
- Current [Cloud Sessions milestones](../../../../../../milestones/2026-11-19-Cloud-Sessions.milestones.org) (LEGACY-M10) and historical service designs:
  - [ChatGPT.design.md](ChatGPT.design.md)
  - [Claude.design.md](Claude.design.md)
  - [Gemini.design.md](Gemini.design.md)
  - [Grok.design.md](Grok.design.md)
  - [DeepSeek.design.md](DeepSeek.design.md)
  - [ChatZAI.design.md](ChatZAI.design.md)
  - [Kimi.design.md](Kimi.design.md)
