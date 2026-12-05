<!-- cspell:words HLTH PLCS tccutil hyprctl focuswindow WINDOWID fevil fadmin ccount guiassert -->

# AH CLI Specification

> **Notice:** The Agent Harbor CLI specification has been modularized into dedicated command documents under [`specs/CLI/`](CLI/README.md), modeled after our standard multi-file CLI specification architecture.
>
> For the complete CLI overview, global options, runtime architecture, multiplexer integration, and configuration conventions, see:
> 👉 **[specs/CLI/README.md](CLI/README.md)**

## Command Specifications

| Command Group                                                                   | Specification                                    | Summary                                                                                                               |
| ------------------------------------------------------------------------------- | ------------------------------------------------ | --------------------------------------------------------------------------------------------------------------------- |
| `ah server`                                                                     | [server.md](CLI/server.md)                       | Long-lived server, package activation hooks, enrollment agent, worker daemons, and fleet orchestration                |
| `ah` / `ah tui`                                                                 | [tui.md](CLI/tui.md)                             | Interactive terminal dashboard, Arena mode, multiplexer integration                                                   |
| `ah task`                                                                       | [task.md](CLI/task.md)                           | Task creation, execution locations, scheduled tasks, and remote runs                                                  |
| `ah session`                                                                    | [session.md](CLI/session.md)                     | Session lifecycle, interactive driving, sharing, viewing, diffs, and timeline                                         |
| `ah snapshot` / `ah branch`                                                     | [snapshot.md](CLI/snapshot.md)                   | Filesystem snapshots, branching, feedback, and REST parity matrix                                                     |
| `ah manager`                                                                    | [manager.md](CLI/manager.md)                     | Manager agent channels and chat network onboarding                                                                    |
| `ah repo` / `ah project`                                                        | [repo.md](CLI/repo.md)                           | Repository discovery, instructions, health checks, and browser profiles                                               |
| `ah runtime`                                                                    | [runtime.md](CLI/runtime.md)                     | Runtime agent and host capability inspection                                                                          |
| `ah config`                                                                     | [config.md](CLI/config.md)                       | Layered configuration inspection and editing                                                                          |
| `ah service` / `ah webui`                                                       | [webui.md](CLI/webui.md)                         | Local service and WebUI launcher convenience commands                                                                 |
| `ah shell-completion`                                                           | [completion.md](CLI/completion.md)               | Shell autocompletion script generation and installation                                                               |
| `ah bundle` / `ah ask` / `ah research` / `ah spec` / `ah plan` / `ah implement` | [ai-workflow.md](CLI/ai-workflow.md)             | AI research campaigns, bundle creation, and spec/plan workflows                                                       |
| `ah chat` / `ah cloud-agent`                                                    | [chat.md](CLI/chat.md)                           | Cloud LLM chat and ephemeral agent sessions                                                                           |
| `ah vm`                                                                         | [vm.md](CLI/vm.md)                               | VM management, lifecycle, recipes, and virtualization drivers                                                         |
| `ah cloud aws`                                                                  | [cloud-aws.md](CLI/cloud-aws.md)                 | AWS account contract tools: audit and reap of `ah:managed` resources                                                  |
| `ah executor`                                                                   | [executor.md](CLI/executor.md)                   | Remote executor management, status, and draining                                                                      |
| `ah gc`                                                                         | [gc.md](CLI/gc.md)                               | Garbage collection of workspaces, sessions, and snapshots                                                             |
| `ah search`                                                                     | [search.md](CLI/search.md)                       | Semantic indexing and repository search                                                                               |
| `ah lint`                                                                       | [lint.md](CLI/lint.md)                           | Specification and milestone linting gates                                                                             |
| `ah milestone`                                                                  | [milestone.md](CLI/milestone.md)                 | Milestone tracking, status queries, and verification gates                                                            |
| `ah voice`                                                                      | [voice.md](CLI/voice.md)                         | Voice interface and transcription channels                                                                            |
| `ah workspace`                                                                  | [workspace.md](CLI/workspace.md)                 | Workspace allocation, isolation modes, and path management                                                            |
| `ah execution-profile`                                                          | [execution-profile.md](CLI/execution-profile.md) | Shared execution profiles: pure preview, publication and revisions                                                    |
| `ah <agent>` (direct launchers)                                                 | [direct-launchers.md](CLI/direct-launchers.md)   | Direct launchers — Claude, Codex, Gemini, Copilot, Cursor, Goose, Grok, Muse, ZCode, Amp, OpenCode, Qwen, AntiGravity |
| `ah code`                                                                       | [code.md](CLI/code.md)                           | Direct coding agent launcher                                                                                          |
| `ah review`                                                                     | [review.md](CLI/review.md)                       | Automated code review workflows                                                                                       |
| `ah login` / `ah logout`                                                        | [login.md](CLI/login.md)                         | Authentication to platform, device flows, and session invalidation                                                    |
| `ah credentials`                                                                | [credentials.md](CLI/credentials.md)             | Encrypted vault credential inspection, storage, and synchronization                                                   |
| `ah extensions`                                                                 | [extensions.md](CLI/extensions.md)               | Extensions bundle package management (skills, MCP servers, plugins)                                                   |
| `ah browser` / `ah browser-profiles`                                            | [browser.md](CLI/browser.md)                     | Browser automation, profile management, and cookie synchronization                                                    |
| `ah ssh` / `ah winrm`                                                           | [ssh.md](CLI/ssh.md)                             | Remote agentic sessions over SSH and WinRM                                                                            |
| `ah onboard`                                                                    | [onboard.md](CLI/onboard.md)                     | First-run interactive onboarding wizard                                                                               |
| `ah open`                                                                       | [open.md](CLI/open.md)                           | `agentharbor://` URL scheme dispatcher and editor file opening                                                        |
| `ah team` / `ah grants`                                                         | [team.md](CLI/team.md)                           | Organization team management and BYOS authorization grant control                                                     |
| `ah profile badge`                                                              | [profile.md](CLI/profile.md)                     | Public telemetry badge settings, README embed snippet and static export                                               |
| `ah desktop`                                                                    | [desktop.md](CLI/desktop.md)                     | Accessibility tree inspection, window matching, and GUI automation actions                                            |
| `ah system`                                                                     | [system.md](CLI/system.md)                       | System-level configuration and hardware inspection                                                                    |

## Two graphs, and three commands named `branch`

Stated here because this index is where a reader looking for "the CLI spec"
arrives, and because conflating the two is what made one command look like the
answer to the other's question:

- A session's **branch DAG** is its _timeline forks_ — created by
  [`ah session branch`](CLI/session.md#ah-session-timelinetime-travelbranching),
  listed by `ah session branches`, edged by `forkedFrom.parentSessionId`.
- A session's **session DAG** is what it _spawned_ — recorded in
  `parentSessionIds` by the shared spawn path, listed by
  [`ah session children` and `ah session tree`](CLI/session.md#ah-session-children--ah-session-tree).

`ah session branches` reports the **branch** DAG. It is not the command that
answers "what did my session spawn?", however close its name reads; that is
`ah session children`.

And `branch` names three different objects across three neighbouring commands:
`ah session branch` forks a **session**, `ah session branches` lists the
**branch DAG**, and [`ah branch`](CLI/snapshot.md#ah-branch) manages
**filesystem** branches. See
[session.md](CLI/session.md#three-commands-are-named-branch-for-three-different-objects)
for the table.

## Backward Compatibility Anchors

The anchors below ensure existing cross-references from specs, contributor guides, and milestone plans remain functional:

- <a id="2-tasks"></a>**Tasks**: see [task.md](CLI/task.md)
- <a id="ah-task-1"></a>**ah task**: see [task.md](CLI/task.md)
- <a id="ah-task-create"></a>**ah task create**: see [task.md](CLI/task.md#ah-task-create)
- <a id="scheduled-tasks"></a>**Scheduled Tasks**: see [task.md](CLI/task.md#ah-task---schedule)
- <a id="ah-session-logs"></a>**ah session logs**: see [session.md](CLI/session.md#ah-session-listshowlogsprompt)
- <a id="ah-session-show"></a>**ah session show**: see [session.md](CLI/session.md#ah-session-listshowlogsprompt)
- <a id="ah-session-share"></a>**ah session share**: see [session.md](CLI/session.md#ah-session-share)
- <a id="ah-session-join"></a>**ah session join**: see [session.md](CLI/session.md#ah-session-share)
- <a id="ah-session-attach"></a>**ah session attach**: see [session.md](CLI/session.md#ah-session-view)
- <a id="ah-session-view"></a>**ah session view**: see [session.md](CLI/session.md#ah-session-view)
- <a id="ah-session-audit"></a>**ah session audit**: see [session.md](CLI/session.md#ah-session-audit)
- <a id="ah-session-timeline"></a>**ah session timeline**: see [session.md](CLI/session.md#ah-session-timelinetime-travelbranching)
- **ah session contract**: see [session.md](CLI/session.md#ah-session-contract)
- <a id="ah-session-children"></a><a id="ah-session-tree"></a>**ah session children / ah session tree**: see [session.md](CLI/session.md#ah-session-children--ah-session-tree)
- <a id="ah-session-branches"></a>**ah session branches**: see [session.md](CLI/session.md#the-session-dag-and-the-branch-dag-are-two-different-graphs)
- <a id="ah-branch"></a>**ah branch**: see [snapshot.md](CLI/snapshot.md#ah-branch)
- <a id="ah-health"></a>**ah health**: see [repo.md](CLI/repo.md#ah-health)
- <a id="ah-health-fix-proxy-trust"></a>**ah health fix-proxy-trust**: see [repo.md](CLI/repo.md#ah-health-fix-proxy-trust)
- <a id="ah-health-fix-accessibility"></a>**ah health fix-accessibility**: see [repo.md](CLI/repo.md#ah-health-fix-accessibility)
- <a id="ah-health-fix-screen-recording"></a>**ah health fix-screen-recording**: see [repo.md](CLI/repo.md#ah-health-fix-screen-recording)
- <a id="ah-desktop-doctor"></a>**ah desktop doctor** (deprecated alias of `ah health`'s desktop automation section): see [desktop.md](CLI/desktop.md#ah-desktop-doctor-deprecated)
- <a id="ah-browser-profiles"></a>**ah browser-profiles**: see [browser.md](CLI/browser.md#ah-browser-profiles)
- <a id="ah-bundle"></a>**ah bundle**: see [ai-workflow.md](CLI/ai-workflow.md#ah-bundle)
- <a id="ah-spec"></a>**ah spec**: see [ai-workflow.md](CLI/ai-workflow.md#ah-spec)
- <a id="ah-research-feature-discovery-lifecycle"></a>**ah research**: see [ai-workflow.md](CLI/ai-workflow.md#ah-research-feature-discovery-lifecycle)
- <a id="9a-ai-ask--research-ah-ask-ah-research"></a>**AI Ask & Research**: see [ai-workflow.md](CLI/ai-workflow.md)
- <a id="9a-ai-ask--research-ah-bundle-ah-ask-ah-research-ah-spec-ah-plan-ah-implement"></a>**AI Workflows**: see [ai-workflow.md](CLI/ai-workflow.md)
- <a id="ah-agent-command--agent-invoked-in-session-commands"></a>**ah agent command**: see [server.md](CLI/server.md#ah-agent-command--agent-invoked-in-session-commands)
- <a id="ah-agent-inject-into-parent--provisional"></a>**ah agent inject-into-parent**: see [server.md](CLI/server.md)
- <a id="ah-server-autostart--ah-server-remote-tasks"></a><a id="ah-daemon-autostart--ah-daemon-remote-tasks"></a>**Server Autostart & Remote Tasks**: see [server.md](CLI/server.md#ah-server-autostart--ah-server-remote-tasks)
- <a id="20-direct-agent-launchers-ah-codex-ah-claude-"></a>**Direct Agent Launchers**: see [direct-launchers.md](CLI/direct-launchers.md)
- <a id="21-code-ah-code"></a>**ah code**: see [code.md](CLI/code.md)
- <a id="22-review-ah-review"></a>**ah review**: see [review.md](CLI/review.md)
- <a id="23-milestone-verification-ah-milestone"></a>**Milestone Verification**: see [milestone.md](CLI/milestone.md)
- <a id="vm-sandbox-sandbox-type-vm"></a>**VM Sandbox**: see [vm.md](CLI/vm.md)
- <a id="filesystem-path-classes"></a>**Filesystem Path Classes**: see [README.md](CLI/README.md#modes-of-operation)
