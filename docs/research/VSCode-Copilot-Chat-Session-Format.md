# VS Code Copilot Chat session format

How VS Code persists the sessions of its chat view, where GitHub Copilot Chat
is the default agent, and how Agent Harbor reads them
(`crates/ah-agents/src/copilot_chat_session/`,
`crates/ah-agents/src/session_watchers/copilot_chat.rs`). This is FSA2m class
M7 of `milestones/2026-10-21-Fleet-Session-Archive.milestones.org`.

This format is not the Copilot CLI's. The Copilot CLI (`copilot`, agent
`copilot`) writes `~/.copilot/session-state/<id>/events.jsonl` event logs of
its own schema. Agent Harbor reads the VS Code chat sessions as a separate
agent, `copilot-chat` (`AgentType::CopilotChat`).

Sources. VS Code's chat model is open source. Everything below comes from these
files, plus key-level inspection of real sessions on one macOS host. That
inspection recorded key paths, value types and discriminator values only. No
content was read or copied.

- `src/vs/workbench/contrib/chat/common/model/chatModel.ts`
  (<https://github.com/microsoft/vscode/blob/main/src/vs/workbench/contrib/chat/common/model/chatModel.ts>):
  `ISerializableChatData` versions 1 to 3, `ISerializableChatRequestData`,
  `SerializedChatResponsePart`.
- `src/vs/workbench/contrib/chat/common/chatService/chatService.ts`
  (<https://github.com/microsoft/vscode/blob/main/src/vs/workbench/contrib/chat/common/chatService/chatService.ts>):
  the response part kinds and `IChatToolInvocationSerialized`.
- `src/vs/workbench/contrib/chat/common/model/chatSessionStore.ts`
  (<https://github.com/microsoft/vscode/blob/main/src/vs/workbench/contrib/chat/common/model/chatSessionStore.ts>):
  where sessions are stored, and the choice between a flat file and a log.
- `src/vs/workbench/contrib/chat/common/model/objectMutationLog.ts` and
  `chatSessionOperationLog.ts`
  (<https://github.com/microsoft/vscode/blob/main/src/vs/workbench/contrib/chat/common/model/objectMutationLog.ts>):
  the log format.

## Where the sessions are

The VS Code user directory is:

- `~/Library/Application Support/<product>/User` on macOS;
- `$XDG_CONFIG_HOME/<product>/User` on Linux (default `~/.config`);
- `%APPDATA%\<product>\User` on Windows.

`<product>` is `Code` for the stable release and `Code - Insiders` for
Insiders. The two keep separate stores.

| path under `User/`                                       | holds                                                                                                |
| -------------------------------------------------------- | ---------------------------------------------------------------------------------------------------- |
| `workspaceStorage/<window id>/chatSessions/<id>.json`    | a session of a folder or workspace window, as one document (before VS Code 1.109)                    |
| `workspaceStorage/<window id>/chatSessions/<id>.jsonl`   | the same session as an append log (1.109 and later; `chat.useLogSessionStorage`, on by default)      |
| `workspaceStorage/<window id>/workspace.json`            | `{"folder": "<uri>"}` or `{"workspace": "<uri of a workspace file>"}`: the window's folder           |
| `workspaceStorage/<window id>/chatEditingSessions/<id>/` | the chat session's editing state (`state.json`, `contents/<hash>`). This is not a session; see below |
| `globalStorage/emptyWindowChatSessions/<id>.json[l]`     | the sessions of windows with no folder (before that, `workspaceStorage/no-workspace/chatSessions/`)  |
| `globalStorage/transferredChatSessions/<id>.json`        | a session handed to another window, kept until that window takes it                                  |

VS Code reads the `.jsonl` log first and falls back to the `.json` file
(`readSessionFromLocation`). When a session has both files, the log is the
session and the flat file is a stale copy. Discovery keeps one file per session
id within a user directory (`keep_one_copy_per_session`). It prefers, in order:

1. the window's own store over a transferred copy;
2. the log over the flat file;
3. the most recently written file.

The audit counts every other copy as `duplicate-copy`.

A window's working directory comes from `workspace.json`. A `folder` that is a
`file://` URI is the directory. A `workspace` URI names a multi-root workspace
file: a `.code-workspace` file, or VS Code's own
`User/Workspaces/<id>/workspace.json` for an untitled workspace. The reader
takes that file's first folder, `folders[0].path` resolved against the file, or
`folders[0].uri`
(<https://code.visualstudio.com/docs/editing/workspaces/multi-root-workspaces#_workspace-file-schema>).
VS Code deletes an untitled workspace's file when the workspace is closed for
good, and a remote (`vscode-remote://`) folder names no local directory. In
those cases the session has no working directory. On the m4 host, 15 sessions
of deleted untitled workspaces and 2 empty-window sessions are like this; the
audit reports them as `sessions_without_cwd`. A sessions-window session
records `workingDirectory`, which the reader uses first.

`chatEditingSessions/<id>/state.json` (`version` 2) holds the files the chat
session edited: `initialFileContents`, `linearHistory` with its snapshots and
undo stops, `recentSnapshot` and `pendingSnapshot`. `contents/<hash>` files
hold the snapshot texts. This is editor state keyed by the chat session's id.
The conversation, including each edit as a response part, is the chat session's
own file. The audit counts these files as `not-a-session:chat-editing-state`
(`NonSessionStoreFile::CopilotChatEditingState`).

## The document

A flat file is one `ISerializableChatData` document. The m4 corpus holds
version 3 only, but the reader accepts versions 1 to 3:

- `version`, `sessionId`, `creationDate` (epoch milliseconds), `lastMessageDate`;
- `customTitle` (version 3; version 2 has `computedTitle`);
- `initialLocation` (`panel`, …), `requesterUsername`, `responderUsername`;
- `isImported`, `inputState` (the draft in the input box, with `selectedModel`);
- `requests[]`.

Each request (`ISerializableChatRequestData`) has:

- `requestId`, `timestamp`;
- `message`: `{text, parts[]}`, or a plain string in the oldest format;
- `variableData.variables[]`: the user's attachments, of `kind` `file`,
  `image`, `promptFile`, `tool`, …;
- `agent` (`id`, e.g. `github.copilot.editsAgent`), `modelId`, `modeInfo`;
- `isCanceled`, `confirmation`;
- `response[]`, `result`, `contentReferences[]`, `codeCitations[]`,
  `followups[]`, `editedFileEvents[]`.

`result` holds `timings` (`firstProgress`, `totalElapsed`), `errorDetails`
(`message`, `responseIsIncomplete`, …) and `metadata`. The Copilot Chat
extension writes `metadata` with `agentId`, `modelMessageId`, `codeBlocks`,
`renderedUserMessage` and `renderedGlobalContext`, plus two fields the reader
uses:

- `toolCallRounds[]`: the model's turns, each `{id, response, toolCalls[],
toolInputRetry, thinking?, summary?}`, with `toolCalls[]` of `{id, name,
arguments}` (`arguments` is a JSON string);
- `toolCallResults`: an object keyed by the model's call id, each value a
  `LanguageModelToolResult` (`$mid` 20) whose `content[]` holds text parts
  (`$mid` 21, `{value}`), prompt-tsx parts (`$mid` 22, `{value: {node}}`) or
  data parts (`$mid` 23, `{mimeType, data}`).

A prompt-tsx node tree has element nodes (`type` 1, with `children`) and text
nodes (`type` 2, `{text, lineBreakBefore, priority}`).

### Response parts

`response[]` lists the parts the chat view rendered, in order. A part without a
`kind` is a markdown string (`IMarkdownString`: `{value, isTrusted?,
supportThemeIcons, supportHtml, baseUri?, uris?}`), and the oldest files hold
plain strings. These kinds occur on m4:

| kind                                                        | what it is                                                                                                                                                                                |
| ----------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| (none)                                                      | markdown text                                                                                                                                                                             |
| `inlineReference`                                           | a file or symbol link inside the text: `inlineReference` is a URI, or `{name, kind, location, containerName}`                                                                             |
| `thinking`                                                  | reasoning: `value` is a string or a list of strings, with `id` and `metadata`                                                                                                             |
| `prepareToolInvocation`                                     | the view announcing a tool it is about to call (`toolName`)                                                                                                                               |
| `toolInvocationSerialized`                                  | a tool call: `toolId`, `toolCallId`, `invocationMessage`, `pastTenseMessage`, `isConfirmed`, `isComplete`, `resultDetails`, `toolSpecificData`, `presentation`, `source`, `originMessage` |
| `textEditGroup`                                             | the edits applied to one file (`uri`, `edits[][]`, `done`)                                                                                                                                |
| `codeblockUri`                                              | links a code block of the markdown to the file it edits (`uri`, `isEdit`)                                                                                                                 |
| `undoStop`                                                  | an undo checkpoint of the editing session                                                                                                                                                 |
| `progressMessage`, `progressTask`, `progressTaskSerialized` | status lines                                                                                                                                                                              |
| `mcpServersStarting`                                        | the MCP servers starting (`didStartServerIds`)                                                                                                                                            |
| `confirmation`                                              | a confirmation prompt (`title`, `message`, `buttons`, `isUsed`)                                                                                                                           |
| `command`                                                   | a command button                                                                                                                                                                          |
| `warning`                                                   | a warning (`content`)                                                                                                                                                                     |

`chatService.ts` declares more kinds that m4 does not hold:

- `markdownContent`, `markdownVuln`;
- `notebookEditGroup`, `workspaceEdit`, `textEdit`, `externalEdits`;
- `elicitation*`, `questionCarousel`, `planReview`;
- `extensions`, `pullRequest`, `treeData`, `multiDiffData`;
- `usage`, `info`, `hook`;
- the live `toolInvocation`.

The reader converts the markdown and tool kinds among them and gives the
others a reason or carries them as unknown (below).

`resultDetails` takes one of two shapes:

- `{input, output[], isError}`: `input` is a JSON string, and `output[]` holds
  `{type: "text" | "embed", value}` or `{type: "data", mimeType, value64}`;
- the list of URIs or `Location`s a search tool found.

`toolSpecificData` is `{kind: "terminal", command | commandLine.original,
language}`, `{kind: "input", rawInput}`, `{kind: "todoList", …}`, and so on.

The tool invocation parts and the model's rounds describe the same calls, but
under different ids. On m4, none of the 2,939 invocation `toolCallId`s appears
among the round call ids or the `toolCallResults` keys. When a request's rounds
hold as many calls as its response holds invocations (127 of 145 requests on
m4), the calls pair one to one, in order. The extension invokes a round's calls
in order, and the view appends one part per invocation. In the other requests,
some invocations never ran: a cancelled turn, or a confirmation the user
denied.

### The log (`.jsonl`)

From VS Code 1.109, a session is an `ObjectMutationLog`. Each line is one
entry:

| `kind` | entry               | effect                                                                               |
| ------ | ------------------- | ------------------------------------------------------------------------------------ |
| `0`    | `{kind, v}`         | the whole state. It is only the first line, or the first line of a compacted rewrite |
| `1`    | `{kind, k, v}`      | set the member at path `k` (object keys and array indexes) to `v`                    |
| `2`    | `{kind, k, v?, i?}` | the array at `k`: truncate it to length `i` when `i` is set, then append `v`         |
| `3`    | `{kind, k}`         | delete the member at `k`                                                             |

Replaying the entries in order (`mutation_log::replay`, as
`ObjectMutationLog.read` does) yields the document a flat file would hold. A
line that does not apply, such as a line cut short by a crash, is counted and
skipped, so that everything before it is still read. VS Code refuses such a log
outright, so what those lines held is lost: the count is rendered as a last
`rejected_log_entries` record, which converts to `Unknown` with no reason and
which the audit counts as `unknown`. A log with no `kind` 0
entry has no state, and reading it is a failure (`read:log-without-initial-state`).
The one log on m4 is an initial state with no request, followed by one `kind` 1
entry that sets `inputState.selectedModel`.

## Conversion

The document is rendered as one record per unit of the conversation
(`copilot_chat_session::render`), which the watcher converts:

| record                 | from                                                                                                            | converts to                                                                                                                            |
| ---------------------- | --------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------- |
| `session`              | the document                                                                                                    | `SessionHeader`: `sessionId` (else the file stem), the working directory, and title, model, store and format as metadata               |
| `request`              | `message.text`, attachments, `modelId`, `agent.id`                                                              | `UserMessage`: the prompt, then one `[attachment: <kind> <name> <file>]` line per attachment. Attachment content is not in the session |
| `markdown`             | a run of consecutive markdown parts, with the `inlineReference` parts inside it inlined as `` `name or path` `` | `AgentMessage`                                                                                                                         |
| `thinking`             | a `thinking` part; or, when the response has none, a `toolCallRounds[].thinking` (older releases)               | `AgentMessage` (thinking)                                                                                                              |
| `tool_call`            | a `toolInvocationSerialized` or `toolInvocation` part                                                           | `ToolUse` with the part's `toolId` and `toolCallId`, then `ToolResult` (see below)                                                     |
| `references`           | `contentReferences[]`                                                                                           | nothing: `injected-context`                                                                                                            |
| `error`                | `result.errorDetails`                                                                                           | nothing: `error-notice`                                                                                                                |
| `response_part`        | any other part, with its `kind`                                                                                 | nothing, under the reason of the table below; a kind with no reason is `Unknown`                                                       |
| `rejected_log_entries` | the count of a `.jsonl` log's lines that did not apply (see above)                                              | `Unknown`, with no reason                                                                                                              |

A tool call's arguments and result come from the request's model call when the
calls pair one to one, that is when the rounds hold as many calls as the
response holds invocations. The arguments are then the call's parsed
`arguments`, and the result is the text of its `toolCallResults` entry
(`"args_source": "model"`). Otherwise the part's own data is used
(`"args_source": "view"`):

- arguments: `resultDetails.input`, else the terminal command, else
  `rawInput`, else the `invocationMessage`;
- result: the `resultDetails` output, or the list of URIs found, else the
  `pastTenseMessage`.

`isError` (or a `resultError`) marks the result as an error.

Times. A request records when it was sent (`timestamp`). Response parts record
no time of their own, except the `startedAt` of recent releases' tool
invocations. A part takes its own time when it has one, else its request's.

Live reads. VS Code rewrites a flat file whole and appends to a log, so the
live watcher renders the session again whenever the file's size or
modification time changes. Each record has a key that is stable across
renderings (the request id and the part's position). A record with a new key
is emitted. A record whose rendering changed since it was emitted emits only
what it newly converts to:

- a markdown run (or a thinking part) that streamed more text is emitted again
  whole, as the Gemini CLI watcher re-emits a message appended again with more
  in it;
- a tool call whose result arrived emits its `ToolResult`. Its `ToolUse` is
  not emitted again, even when the model rounds of the finished turn change
  its arguments.

A complete read (`inspect`, `convert`, the audit) renders the file once and
sees every record once, in its final form.

### Records not converted by design

| record / part kind                                                                                                                                                                                                                        | reason             | why                                                                                                                                                          |
| ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `textEditGroup`, `codeblockUri`, `notebookEditGroup`, `notebookEdit`, `workspaceEdit`, `textEdit`, `externalEdits`, `externalEdit`                                                                                                        | `applied-edit`     | The edit a tool call or an edit-mode response applied. The call, or the code block of the markdown, is the conversation; the editing session keeps the edits |
| `undoStop`                                                                                                                                                                                                                                | `file-history`     | The editing session's undo checkpoint                                                                                                                        |
| `prepareToolInvocation`, `progressMessage`, `progressTask`, `progressTaskSerialized`, `progressTaskResult`, `mcpServersStarting`, `mcpServersStartingSlow`, `command`, `confirmation`, `info`, `systemNotification`, `autoModeResolution` | `ui-notice`        | Status lines and widgets of the view. The invocation part that follows a `prepareToolInvocation` is the call; the request records a confirmation's choice    |
| `warning`, `error`                                                                                                                                                                                                                        | `error-notice`     | An error or warning the view showed                                                                                                                          |
| `usage`, `usedContext`                                                                                                                                                                                                                    | `runtime-state`    | Token and context accounting                                                                                                                                 |
| `references`, `reference`, `codeCitation`                                                                                                                                                                                                 | `injected-context` | The files given to the model as context, and license citations                                                                                               |
| a `request` with no text and no attachment; an empty `markdown` or `thinking` (VS Code writes empty thinking parts to end a reasoning block)                                                                                              | `empty-content`    | Nothing to convert                                                                                                                                           |

A part of any other kind is carried as `Unknown`, with no reason, and the audit
counts it as `unknown`. This applies to the declared kinds m4 does not hold
(`elicitation2`, `elicitationSerialized`, `questionCarousel`, `planReview`,
`extensions`, `pullRequest`, `treeData`, `multiDiffData`, `hook`, …) and to
kinds of future releases. Request fields that are not rendered:

- `followups[]`: suggested next prompts;
- `codeCitations[]`: license citations of generated code;
- `editedFileEvents[]`: the view's record of files the user kept or undid;
- `result.metadata`, other than its rounds and results: prompt renderings and
  code block metadata;
- `responseMarkdownInfo`;
- the session's `inputState` (a draft) and its avatars.

These hold no turn of the conversation.

A session with no request (a chat view opened and left, which VS Code persists
too) is `empty`. The audit settles it in discovery, as it settles a Cursor
store without a message.

## The m4 corpus

The m4 host holds 67 flat `.json` files and 1 `.jsonl` file:

- Code: 56 window sessions and 3 empty-window sessions;
- Code - Insiders: 6 window sessions, 1 log and 2 empty-window sessions.

All flat files are version 3. The Code - Insiders store is 180 MB, mostly
`chatEditingSessions` snapshots.

`ah session-file audit --agents copilot-chat` on m4 (2026-10-23) found:

| measure                                  | count |
| ---------------------------------------- | ----: |
| sessions                                 |    68 |
| empty sessions                           |    14 |
| records                                  | 9,569 |
| converted                                | 6,400 |
| ignored under the reasons above          | 3,169 |
| unknown                                  |     0 |
| failures                                 |     0 |
| `not-a-session:chat-editing-state` files | 1,119 |

## Writing

Agent Harbor does not write VS Code chat sessions: `convert --to copilot-chat`
is refused. VS Code reopens a session from its own store, and no requirement
asks Agent Harbor to produce one.
