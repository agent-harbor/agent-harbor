/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import path from 'node:path';
import crypto from 'node:crypto';
import { TextDecoder } from 'node:util';

import type {
  AgentHarborFsBranchInfo,
  ListSessionFilesResponse,
  Session,
  SessionEvent,
  SessionFileMetadata,
} from '@agent-harbor/rest-client';
import * as vscode from 'vscode';

import { createDaemonClient, type AgentHarborDaemonClient } from './daemon-client.js';
import type { AgentHarborExtensionApi } from './extension.js';
import {
  chatStatusKind,
  presentTaskGroup,
  RESUME_COMMAND,
  resumeTaskGroup,
  resumeTarget,
  type ResumeOutcome,
} from './session-state.js';

export type SidebarSurface = 'webview' | 'chat-sessions' | 'both';

const CHAT_SESSION_TYPE = 'agent-harbor';
const CHAT_SESSION_SCHEME = 'agent-harbor-chat';
const CHAT_PARTICIPANT_ID = 'agent-harbor.agent-harbor-vscode-extension';
const REFRESH_INTERVAL_MS = 1000;
const TEST_STATE_COMMAND = 'agentHarbor.test.chatSessions.state';
const TEST_CONTENT_COMMAND = 'agentHarbor.test.chatSessions.content';
const TEST_REFRESH_COMMAND = 'agentHarbor.test.chatSessions.refresh';
const utf8Decoder = new TextDecoder();

interface EventHistoryResponse {
  events: SessionEvent[];
  has_more: boolean;
  oldest_timestamp: number;
  total_count: number;
}

interface TaskSessionGroup {
  taskId: string;
  title?: string;
  root: Session;
  sessions: Session[];
  status: string;
  createdAt: string;
  endedAt?: string;
}

interface ChangedFileSnapshot {
  path: string;
  status: string;
  branchId: string;
  sessionId: string;
  uri: string;
  originalUri?: string;
  modifiedUri?: string;
  insertions: number;
  deletions: number;
  baseSnapshotId: string;
  snapshotId: string;
}

export interface ChatSessionsDiagnostics {
  surface: SidebarSurface;
  available: boolean;
  registered: boolean;
  itemCount: number;
  lastRefreshAt?: string;
  lastError?: string;
  items: Array<{
    taskId: string;
    label: string;
    status?: string;
    /** The daemon status the item was built from (`stopped`, `running`, ...). */
    daemonStatus?: string;
    /** `Stopped` / `Interrupted` for a dormant task, which has no `status`. */
    stateLabel?: string;
    resumable: boolean;
    description?: string;
    tooltip?: string;
    resource: string;
    sessionIds: string[];
    changedFiles: ChangedFileSnapshot[];
  }>;
}

interface ContentSnapshot {
  title?: string;
  resource: string;
  messageCount: number;
  messages: Array<{
    role: 'user' | 'assistant';
    sessionId?: string;
    eventType?: string;
    text: string;
    sha256: string;
  }>;
}

function serializeError(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return value !== null && typeof value === 'object' && !Array.isArray(value);
}

export function sidebarSurface(): SidebarSurface {
  const configured = vscode.workspace
    .getConfiguration('agentHarbor')
    .get<string>('sidebar.surface', 'webview');
  return configured === 'chat-sessions' || configured === 'both' ? configured : 'webview';
}

export function shouldRegisterWebviewSurface(surface = sidebarSurface()): boolean {
  return surface === 'webview' || surface === 'both';
}

function taskResource(taskId: string): vscode.Uri {
  return vscode.Uri.from({
    scheme: CHAT_SESSION_SCHEME,
    authority: 'task',
    path: `/${encodeURIComponent(taskId)}`,
  });
}

function taskIdFromResource(resource: vscode.Uri | undefined): string | undefined {
  if (
    resource === undefined ||
    resource.scheme !== CHAT_SESSION_SCHEME ||
    resource.authority !== 'task'
  ) {
    return undefined;
  }
  const encoded = resource.path.replace(/^\/+/, '');
  return encoded.length > 0 ? decodeURIComponent(encoded) : undefined;
}

/**
 * The task id a resume command was invoked for: a `ChatSessionItem` (what the
 * extension host passes from the item's menu), its resource URI, or a task id.
 */
function taskIdFromCommandTarget(target: unknown): string | undefined {
  if (typeof target === 'string') {
    return target.length > 0 ? target : undefined;
  }
  if (target instanceof vscode.Uri) {
    return taskIdFromResource(target);
  }
  if (isRecord(target) && target['resource'] instanceof vscode.Uri) {
    return taskIdFromResource(target['resource']);
  }
  return undefined;
}

function labelsFor(session: Session): Record<string, string> {
  const task = (session as Session & { task?: { labels?: Record<string, string> } }).task;
  return {
    ...(session.labels ?? {}),
    ...(task?.labels ?? {}),
  };
}

function taskIdFor(session: Session): string | undefined {
  const labels = labelsFor(session);
  return (
    labels['agentHarbor.taskId'] ??
    labels['agentHarborTaskId'] ??
    labels['taskId'] ??
    labels['task_id']
  );
}

function taskTitleFor(session: Session): string | undefined {
  const labels = labelsFor(session);
  return (
    labels['agentHarbor.taskTitle'] ??
    labels['agentHarborTaskTitle'] ??
    labels['taskTitle'] ??
    labels['title']
  );
}

function rootSessionFor(session: Session, byId: Map<string, Session>): Session {
  let current = session;
  const seen = new Set<string>();
  while (current.parentSessionIds?.length && !seen.has(current.id)) {
    seen.add(current.id);
    const parent = byId.get(current.parentSessionIds[0]!);
    if (parent === undefined) {
      break;
    }
    current = parent;
  }
  return current;
}

function workspaceMountPath(session: Session): string | undefined {
  const workspace = session.workspace as { mountPath?: string; mount_path?: string } | undefined;
  return workspace?.mountPath ?? workspace?.mount_path;
}

function sessionBranchId(session: Session): string | undefined {
  return (
    session.agentharborfsBranchId ??
    (session as Session & { agentharborfs_branch_id?: string }).agentharborfs_branch_id
  );
}

function stringField(record: object, camel: string, snake?: string): string | undefined {
  const source = record as Record<string, unknown>;
  const value = source[camel] ?? (snake !== undefined ? source[snake] : undefined);
  return typeof value === 'string' ? value : undefined;
}

function createdAtFor(record: object): string {
  return stringField(record, 'createdAt', 'created_at') ?? '';
}

function updatedAtFor(record: object): string {
  return stringField(record, 'updatedAt', 'updated_at') ?? createdAtFor(record);
}

function endedAtFor(record: object): string | undefined {
  return stringField(record, 'endedAt', 'ended_at');
}

function newestAgentHarborFsBranch(
  branches: AgentHarborFsBranchInfo[],
): AgentHarborFsBranchInfo | undefined {
  return [...branches].sort((left, right) => {
    return (
      updatedAtFor(right).localeCompare(updatedAtFor(left)) ||
      createdAtFor(right).localeCompare(createdAtFor(left)) ||
      String(right.id ?? '').localeCompare(String(left.id ?? ''))
    );
  })[0];
}

function statusPriority(status: string): number {
  switch (status) {
    case 'needs_input':
    case 'blocked':
    case 'waiting_for_input':
      return 4;
    case 'running':
    case 'in_progress':
      return 3;
    case 'queued':
    case 'pending':
      return 2;
    // A lost execution (`interrupted`, NI-OD5) is dormant as a stop is.
    case 'failed':
    case 'cancelled':
    case 'stopped':
    case 'interrupted':
    case 'completed':
      return 1;
    default:
      return 0;
  }
}

function groupStatus(sessions: Session[]): string {
  return (
    [...sessions].sort((left, right) => {
      return statusPriority(right.status) - statusPriority(left.status);
    })[0]?.status ?? 'queued'
  );
}

function chatStatus(status: string): vscode.ChatSessionStatus | undefined {
  // `stopped` and `interrupted` map to no status: see `session-state.ts`.
  switch (chatStatusKind(status)) {
    case 'completed':
      return vscode.ChatSessionStatus.Completed;
    case 'failed':
      return vscode.ChatSessionStatus.Failed;
    case 'in_progress':
      return vscode.ChatSessionStatus.InProgress;
    case 'needs_input':
      return vscode.ChatSessionStatus.NeedsInput;
    default:
      return undefined;
  }
}

function chatStatusName(status: vscode.ChatSessionStatus | undefined): string | undefined {
  switch (status) {
    case vscode.ChatSessionStatus.Completed:
      return 'completed';
    case vscode.ChatSessionStatus.Failed:
      return 'failed';
    case vscode.ChatSessionStatus.InProgress:
      return 'in_progress';
    case vscode.ChatSessionStatus.NeedsInput:
      return 'needs_input';
    default:
      return undefined;
  }
}

function millis(value: string | undefined): number | undefined {
  if (value === undefined) {
    return undefined;
  }
  const parsed = Date.parse(value);
  return Number.isFinite(parsed) ? parsed : undefined;
}

function eventTimestamp(event: SessionEvent): string | undefined {
  const record = event as unknown as Record<string, unknown>;
  const value = record['ts'] ?? record['timestamp'];
  if (typeof value === 'string') {
    return value;
  }
  if (typeof value === 'number') {
    return new Date(value > 10_000_000_000 ? value : value * 1000).toISOString();
  }
  return undefined;
}

function eventSessionId(event: SessionEvent): string | undefined {
  const record = event as unknown as Record<string, unknown>;
  const value = record['sessionId'] ?? record['session_id'];
  return typeof value === 'string' ? value : undefined;
}

function decodeTextValue(value: unknown): unknown {
  if (
    Array.isArray(value) &&
    value.every(item => Number.isInteger(item) && item >= 0 && item <= 255)
  ) {
    return utf8Decoder.decode(Uint8Array.from(value as number[]));
  }
  if (Array.isArray(value)) {
    return value.map(item => decodeTextValue(item));
  }
  if (isRecord(value)) {
    return Object.fromEntries(
      Object.entries(value).map(([key, entry]) => [key, decodeTextValue(entry)]),
    );
  }
  return value;
}

function textValue(value: unknown): string | undefined {
  if (value === undefined || value === null) {
    return undefined;
  }
  if (typeof value === 'string') {
    return value;
  }
  if (typeof value === 'number' || typeof value === 'boolean') {
    return String(value);
  }
  if (
    Array.isArray(value) &&
    value.every(item => Number.isInteger(item) && item >= 0 && item <= 255)
  ) {
    return utf8Decoder.decode(Uint8Array.from(value as number[]));
  }
  return JSON.stringify(decodeTextValue(value), null, 2);
}

function eventText(event: SessionEvent): string | undefined {
  switch (event.type) {
    case 'user_input':
      return textValue(event.content);
    case 'log':
      return textValue(event.message);
    case 'error':
      return textValue(event.message);
    case 'thinking':
      return textValue(event.thought);
    case 'tool_execution':
      return [
        `Tool: ${event.tool_name}`,
        event.tool_status ? `Status: ${event.tool_status}` : undefined,
        Object.keys(event.tool_args ?? {}).length > 0
          ? `Args:\n${JSON.stringify(event.tool_args, null, 2)}`
          : undefined,
        textValue(event.tool_output) ? `Output:\n${textValue(event.tool_output)}` : undefined,
        textValue(event.last_line) ? `Last line: ${textValue(event.last_line)}` : undefined,
      ]
        .filter(Boolean)
        .join('\n\n');
    case 'file_edit':
      return [
        `Edited ${textValue(event.file_path) ?? event.file_path}`,
        `+${event.lines_added ?? 0} -${event.lines_removed ?? 0}`,
        textValue(event.diff_preview),
      ]
        .filter(Boolean)
        .join('\n\n');
    case 'file_read':
      return `Read ${textValue(event.file_path) ?? event.file_path}`;
    case 'plan':
      return event.entries
        .map(entry => `- [${entry.status}] ${entry.content} (${entry.priority})`)
        .join('\n');
    case 'turn_complete':
      return `Turn complete: ${event.stop_reason}; ${event.input_tokens} input / ${event.output_tokens} output tokens`;
    case 'diff':
      return [
        `Diff ${event.path}`,
        event.old_text !== undefined || event.new_text !== undefined
          ? ['```diff', event.old_text ?? '', event.new_text ?? '', '```'].join('\n')
          : undefined,
        event.truncated ? (event.full_diff_url ?? 'Diff was truncated') : undefined,
      ]
        .filter(Boolean)
        .join('\n\n');
    case 'status':
      return `Status: ${event.status}`;
    case 'sub_agent': {
      const inner = decodeTextValue(event.innerEvent);
      const innerText = isRecord(inner)
        ? eventText(inner as unknown as SessionEvent)
        : textValue(inner);
      return `Sub-agent ${textValue(event.subAgentId) ?? event.subAgentId}: ${innerText ?? event.innerEvent.type}`;
    }
    case 'delegation':
      return `${event.kind}: ${textValue(event.description) ?? `${event.activeSubAgents}/${event.totalSubAgents} active sub-agents`}`;
    case 'orchestration':
      return `${event.kind}: ${textValue(event.description) ?? JSON.stringify(event.payload ?? {})}`;
    case 'llm_request':
      return `${event.model}: ${event.responseSummary}`;
    case 'context_files':
      return `${event.kind} context files:\n${event.files.map(file => `- ${file.path}`).join('\n')}`;
    case 'progress':
      return `${event.progress}% ${event.stage}`;
    default:
      return textValue(event);
  }
}

function eventRole(event: SessionEvent): 'user' | 'assistant' {
  return event.type === 'user_input' ? 'user' : 'assistant';
}

function chatTurnFor(
  event: SessionEvent,
): vscode.ChatRequestTurn | vscode.ChatResponseTurn | undefined {
  const text = eventText(event)?.trim();
  if (!text) {
    return undefined;
  }
  const sessionId = eventSessionId(event);
  const heading = `**${eventRole(event) === 'user' ? 'User' : 'Agent Harbor'}${sessionId ? ` (${sessionId})` : ''}**`;
  if (eventRole(event) === 'user') {
    return {
      prompt: text,
      participant: CHAT_PARTICIPANT_ID,
      references: [],
      toolReferences: [],
      metadata: { sessionId, eventType: event.type, text },
    } as unknown as vscode.ChatRequestTurn;
  }
  return {
    response: [new vscode.ChatResponseMarkdownPart(`${heading}\n\n${text}`)],
    result: {},
    participant: CHAT_PARTICIPANT_ID,
    metadata: { sessionId, eventType: event.type, text: `${heading}\n\n${text}` },
  } as unknown as vscode.ChatResponseTurn;
}

function textFromTurn(turn: vscode.ChatRequestTurn | vscode.ChatResponseTurn): string {
  const metadata = turn as unknown as { metadata?: { text?: unknown } };
  if (typeof metadata.metadata?.text === 'string') {
    return metadata.metadata.text;
  }
  if ('prompt' in turn) {
    return turn.prompt;
  }
  return turn.response
    .map(part => {
      if (part instanceof vscode.ChatResponseMarkdownPart) {
        return part.value.value;
      }
      return JSON.stringify(part);
    })
    .join('\n');
}

function encodePathSegments(value: string): string {
  return value.split('/').map(encodeURIComponent).join('/');
}

function originalResourceUri(
  branchId: string,
  sessionId: string,
  file: SessionFileMetadata,
): vscode.Uri {
  const sourcePath = file.oldPath ?? file.path;
  const query = new URLSearchParams({
    sessionId,
    snapshotId: file.baseSnapshot.id,
    contentId: file.baseSnapshot.contentId,
    path: sourcePath,
  });
  return vscode.Uri.parse(
    `agentharborfs://branch-bases/${encodeURIComponent(branchId)}/${encodePathSegments(
      sourcePath,
    )}?${query.toString()}`,
  );
}

function modifiedResourceUri(
  branchId: string,
  sessionId: string,
  file: SessionFileMetadata,
): vscode.Uri {
  const query = new URLSearchParams({
    sessionId,
    snapshotId: file.snapshot.id,
    contentId: file.snapshot.contentId,
    path: file.path,
  });
  return vscode.Uri.parse(
    `agentharborfs://${encodeURIComponent(branchId)}/${encodePathSegments(file.path)}?${query.toString()}`,
  );
}

function workspaceFileUri(session: Session, file: SessionFileMetadata): vscode.Uri {
  const mountPath = workspaceMountPath(session);
  return mountPath
    ? vscode.Uri.file(path.join(mountPath, file.path))
    : modifiedResourceUri('', session.id, file);
}

async function fetchSessionEventsHistory(
  client: AgentHarborDaemonClient,
  sessionId: string,
): Promise<EventHistoryResponse> {
  const response = await fetch(
    `${client.apiBaseUrl}/sessions/${encodeURIComponent(sessionId)}/events/history?limit=200`,
    { headers: { Accept: 'application/json' } },
  );
  if (!response.ok) {
    throw new Error(`event history request failed with HTTP ${response.status}`);
  }
  return (await response.json()) as EventHistoryResponse;
}

function eventSortKey(event: SessionEvent, fallback: number): number {
  const timestamp = eventTimestamp(event);
  const parsed = timestamp === undefined ? Number.NaN : Date.parse(timestamp);
  return Number.isFinite(parsed) ? parsed : fallback;
}

async function resolveSessionBranchId(
  client: AgentHarborDaemonClient,
  session: Session,
): Promise<string | undefined> {
  const summary = sessionBranchId(session);
  if (summary !== undefined) {
    return summary;
  }
  const sessionBranches = await client.rest.listAgentHarborFsBranches({ sessionId: session.id });
  const sessionBranch = newestAgentHarborFsBranch(sessionBranches.branches);
  if (sessionBranch !== undefined) {
    return sessionBranch.id;
  }
  const mountPath = workspaceMountPath(session);
  if (mountPath === undefined) {
    return undefined;
  }
  const workspaceBranches = await client.rest.listAgentHarborFsBranches({
    workspacePath: mountPath,
  });
  return newestAgentHarborFsBranch(workspaceBranches.branches)?.id;
}

export class AgentHarborChatSessionsController implements vscode.Disposable {
  private readonly disposables: vscode.Disposable[] = [];
  private controller: vscode.ChatSessionItemController | undefined;
  private contentProvider: AgentHarborChatSessionContentProvider | undefined;
  private timer: NodeJS.Timeout | undefined;
  private lastError: string | undefined;
  private lastRefreshAt: string | undefined;
  private lastGroups = new Map<string, TaskSessionGroup>();

  constructor(
    private readonly output: vscode.OutputChannel,
    private readonly daemonApi: Pick<
      AgentHarborExtensionApi,
      'getDiagnostics' | 'refreshDaemonStatus'
    >,
  ) {}

  start(): void {
    this.disposables.push(
      vscode.commands.registerCommand(TEST_STATE_COMMAND, async () => {
        await this.refreshNow();
        return this.diagnostics();
      }),
      vscode.commands.registerCommand(TEST_REFRESH_COMMAND, () => this.refreshNow()),
      vscode.commands.registerCommand(TEST_CONTENT_COMMAND, async (resource: string) => {
        await this.refreshNow();
        return this.contentSnapshot(vscode.Uri.parse(resource));
      }),
      // Registered whatever the surface, because package.json contributes it
      // to the command palette as well as to the chat-session item's menu.
      vscode.commands.registerCommand(RESUME_COMMAND, (target?: unknown) =>
        this.resumeCommand(target),
      ),
    );

    if (sidebarSurface() === 'webview') {
      this.output.appendLine('Agent Harbor chat sessions disabled by agentHarbor.sidebar.surface.');
      return;
    }

    if (!this.apiAvailable()) {
      this.lastError =
        'VS Code chatSessionsProvider proposed API is not available; use VS Code Insiders with --enable-proposed-api agent-harbor.agent-harbor-vscode-extension.';
      this.output.appendLine(`Agent Harbor chat sessions unavailable: ${this.lastError}`);
      return;
    }

    const participant = vscode.chat.createChatParticipant(CHAT_PARTICIPANT_ID, async () => {
      return;
    });
    this.controller = vscode.chat.createChatSessionItemController(CHAT_SESSION_TYPE, token =>
      this.refresh(token),
    );
    this.controller.resolveChatSessionItem = (item, token) => this.resolveItem(item, token);
    this.contentProvider = new AgentHarborChatSessionContentProvider(this);

    this.disposables.push(
      participant,
      this.controller,
      vscode.chat.registerChatSessionContentProvider(
        CHAT_SESSION_SCHEME,
        this.contentProvider,
        participant,
        { supportsInterruptions: false },
      ),
    );
    this.timer = setInterval(() => void this.refreshNow(), REFRESH_INTERVAL_MS);
    void this.refreshNow();
  }

  dispose(): void {
    if (this.timer !== undefined) {
      clearInterval(this.timer);
      this.timer = undefined;
    }
    for (const disposable of this.disposables.splice(0)) {
      disposable.dispose();
    }
  }

  diagnostics(): ChatSessionsDiagnostics {
    const items: ChatSessionsDiagnostics['items'] = [];
    this.controller?.items.forEach(item => {
      const metadata = item.metadata as
        | {
            taskId?: string;
            sessionIds?: string[];
            changedFiles?: ChangedFileSnapshot[];
            daemonStatus?: string;
            stateLabel?: string;
            resumable?: boolean;
          }
        | undefined;
      items.push({
        taskId: metadata?.taskId ?? taskIdFromResource(item.resource) ?? '',
        label: item.label,
        resumable: metadata?.resumable === true,
        ...(metadata?.daemonStatus !== undefined ? { daemonStatus: metadata.daemonStatus } : {}),
        ...(metadata?.stateLabel !== undefined ? { stateLabel: metadata.stateLabel } : {}),
        ...(typeof item.description === 'string' ? { description: item.description } : {}),
        ...(typeof item.tooltip === 'string' ? { tooltip: item.tooltip } : {}),
        resource: item.resource.toString(),
        sessionIds: metadata?.sessionIds ?? [],
        changedFiles: metadata?.changedFiles ?? [],
        ...(chatStatusName(item.status) !== undefined
          ? { status: chatStatusName(item.status) as string }
          : {}),
      });
    });
    return {
      surface: sidebarSurface(),
      available: this.apiAvailable(),
      registered: this.controller !== undefined,
      itemCount: this.controller?.items.size ?? 0,
      ...(this.lastRefreshAt !== undefined ? { lastRefreshAt: this.lastRefreshAt } : {}),
      ...(this.lastError !== undefined ? { lastError: this.lastError } : {}),
      items,
    };
  }

  async provideChatSessionContent(resource: vscode.Uri): Promise<vscode.ChatSession> {
    const taskId = taskIdFromResource(resource);
    if (taskId === undefined) {
      throw new Error(`unsupported Agent Harbor chat session resource: ${resource.toString()}`);
    }
    const client = await this.daemonClient();
    const group = (await this.resolveGroups(client)).get(taskId);
    if (group === undefined) {
      throw new Error(`Agent Harbor task ${taskId} was not found`);
    }
    const events: SessionEvent[] = [];
    for (const session of group.sessions) {
      const history = await fetchSessionEventsHistory(client, session.id);
      events.push(
        ...history.events.map(event => {
          return {
            ...event,
            sessionId: eventSessionId(event) ?? session.id,
          } as SessionEvent;
        }),
      );
    }
    events.sort((left, right) => eventSortKey(left, 0) - eventSortKey(right, 0));
    const history = events
      .map(event => chatTurnFor(event))
      .filter(
        (turn): turn is vscode.ChatRequestTurn | vscode.ChatResponseTurn => turn !== undefined,
      );
    return {
      title: group.title ?? group.taskId,
      history,
      requestHandler: undefined,
      options: {
        taskId: group.taskId,
        sessionIds: group.sessions.map(session => session.id),
      },
    };
  }

  /**
   * Resume the session of the task a chat-session item stands for. VS Code
   * passes the `ChatSessionItem` when the command runs from the item's menu
   * (`chat/chatSessions`); from the command palette there is no argument, so
   * the user picks among the resumable tasks. A non-resumable task is refused
   * with a message and no request.
   */
  async resumeCommand(target?: unknown): Promise<ResumeOutcome | undefined> {
    let outcome: ResumeOutcome | undefined;
    try {
      const client = await this.daemonClient();
      const groups = await this.resolveGroups(client);
      let taskId = taskIdFromCommandTarget(target);
      if (taskId === undefined) {
        const candidates = Array.from(groups.values()).filter(
          group => resumeTarget(group) !== undefined,
        );
        if (candidates.length === 0) {
          void vscode.window.showInformationMessage('No Agent Harbor session is resumable.');
          return undefined;
        }
        const picked = await vscode.window.showQuickPick(
          candidates.map(group => ({
            label: group.title ?? group.taskId,
            description: presentTaskGroup(group).description,
            taskId: group.taskId,
          })),
          { placeHolder: 'Resume which Agent Harbor session?' },
        );
        if (picked === undefined) {
          return undefined;
        }
        taskId = picked.taskId;
      }
      const group = groups.get(taskId);
      if (group === undefined) {
        outcome = { resumed: false, reason: `Agent Harbor task ${taskId} was not found` };
      } else {
        outcome = await resumeTaskGroup(client.rest, group);
      }
    } catch (error) {
      void vscode.window.showErrorMessage(
        `Agent Harbor could not resume the session: ${serializeError(error)}`,
      );
      return undefined;
    }
    if (outcome.resumed) {
      void vscode.window.showInformationMessage(
        `Agent Harbor is resuming session ${outcome.sessionId}.`,
      );
      await this.refreshNow();
    } else {
      void vscode.window.showWarningMessage(outcome.reason);
    }
    return outcome;
  }

  private async contentSnapshot(resource: vscode.Uri): Promise<ContentSnapshot> {
    const content = await this.provideChatSessionContent(resource);
    const messages = content.history.map(turn => {
      const metadata = turn as unknown as {
        metadata?: { sessionId?: unknown; eventType?: unknown };
      };
      const text = textFromTurn(turn);
      return {
        role: 'prompt' in turn ? ('user' as const) : ('assistant' as const),
        ...(typeof metadata.metadata?.sessionId === 'string'
          ? { sessionId: metadata.metadata.sessionId }
          : {}),
        ...(typeof metadata.metadata?.eventType === 'string'
          ? { eventType: metadata.metadata.eventType }
          : {}),
        text,
        sha256: crypto.createHash('sha256').update(text).digest('hex'),
      };
    });
    return {
      ...(content.title !== undefined ? { title: content.title } : {}),
      resource: resource.toString(),
      messageCount: messages.length,
      messages,
    };
  }

  private apiAvailable(): boolean {
    const chat = vscode.chat as unknown as Record<string, unknown>;
    return (
      typeof chat['createChatSessionItemController'] === 'function' &&
      typeof chat['registerChatSessionContentProvider'] === 'function' &&
      typeof chat['createChatParticipant'] === 'function' &&
      typeof vscode.ChatSessionChangedFile === 'function'
    );
  }

  private async refreshNow(): Promise<void> {
    if (this.controller === undefined) {
      return;
    }
    await this.refresh(new vscode.CancellationTokenSource().token);
  }

  private async refresh(token: vscode.CancellationToken): Promise<void> {
    if (this.controller === undefined || token.isCancellationRequested) {
      return;
    }
    try {
      const client = await this.daemonClient();
      const groups = await this.resolveGroups(client);
      const items = await Promise.all(
        Array.from(groups.values()).map(group => this.createItem(client, group)),
      );
      if (!token.isCancellationRequested) {
        this.controller.items.replace(items);
        this.lastRefreshAt = new Date().toISOString();
        this.lastError = undefined;
      }
    } catch (error) {
      this.lastError = serializeError(error);
      this.output.appendLine(`Agent Harbor chat sessions refresh failed: ${this.lastError}`);
    }
  }

  private async resolveItem(
    item: vscode.ChatSessionItem,
    token: vscode.CancellationToken,
  ): Promise<void> {
    if (this.controller === undefined || token.isCancellationRequested) {
      return;
    }
    const taskId = taskIdFromResource(item.resource);
    if (taskId === undefined) {
      return;
    }
    const group = this.lastGroups.get(taskId);
    if (group === undefined) {
      return;
    }
    const client = await this.daemonClient();
    this.controller.items.add(await this.createItem(client, group));
  }

  private async resolveGroups(
    client: AgentHarborDaemonClient,
  ): Promise<Map<string, TaskSessionGroup>> {
    const response = await client.rest.listSessions({ perPage: 100 });
    const sessions = response.items;
    const byId = new Map(sessions.map(session => [session.id, session]));
    const groups = new Map<string, TaskSessionGroup>();

    for (const session of sessions) {
      const root = rootSessionFor(session, byId);
      const taskId = taskIdFor(root) ?? taskIdFor(session) ?? root.id;
      const title = taskTitleFor(root) ?? taskTitleFor(session);
      const existing = groups.get(taskId);
      if (existing === undefined) {
        groups.set(taskId, {
          taskId,
          ...(title !== undefined ? { title } : {}),
          root,
          sessions: [session],
          status: session.status,
          createdAt: createdAtFor(root),
        });
      } else {
        existing.sessions.push(session);
      }
    }

    for (const group of groups.values()) {
      group.sessions.sort((left, right) => createdAtFor(left).localeCompare(createdAtFor(right)));
      group.status = groupStatus(group.sessions);
      const ended = group.sessions
        .map(session => endedAtFor(session))
        .filter((value): value is string => value !== undefined)
        .sort()
        .at(-1);
      if (ended !== undefined) {
        group.endedAt = ended;
      }
    }
    this.lastGroups = groups;
    return groups;
  }

  private async createItem(
    client: AgentHarborDaemonClient,
    group: TaskSessionGroup,
  ): Promise<vscode.ChatSessionItem> {
    if (this.controller === undefined) {
      throw new Error('Agent Harbor chat session controller is not registered');
    }
    const item = this.controller.createChatSessionItem(
      taskResource(group.taskId),
      group.title ?? group.taskId,
    );
    const presentation = presentTaskGroup(group);
    item.description = presentation.description;
    if (presentation.tooltip !== undefined) {
      item.tooltip = presentation.tooltip;
    }
    const status = chatStatus(group.status);
    if (status !== undefined) {
      item.status = status;
    }
    const lastRequestEnded = group.endedAt !== undefined ? millis(group.endedAt) : undefined;
    item.timing =
      lastRequestEnded !== undefined
        ? { created: millis(group.createdAt) ?? Date.now(), lastRequestEnded }
        : { created: millis(group.createdAt) ?? Date.now() };
    const changedFiles = await this.changedFiles(client, group);
    item.changes = changedFiles.map(file => {
      return new vscode.ChatSessionChangedFile(
        vscode.Uri.parse(file.uri),
        file.originalUri ? vscode.Uri.parse(file.originalUri) : undefined,
        file.modifiedUri ? vscode.Uri.parse(file.modifiedUri) : undefined,
        file.insertions,
        file.deletions,
      );
    });
    item.metadata = {
      taskId: group.taskId,
      rootSessionId: group.root.id,
      sessionIds: group.sessions.map(session => session.id),
      daemonStatus: group.status,
      resumable: presentation.resumable,
      ...(presentation.stateLabel !== undefined ? { stateLabel: presentation.stateLabel } : {}),
      ...(presentation.resumeSessionId !== undefined
        ? { resumeSessionId: presentation.resumeSessionId }
        : {}),
      changedFiles,
    };
    return item;
  }

  private async changedFiles(
    client: AgentHarborDaemonClient,
    group: TaskSessionGroup,
  ): Promise<ChangedFileSnapshot[]> {
    const byKey = new Map<string, ChangedFileSnapshot>();
    for (const session of group.sessions) {
      let files: ListSessionFilesResponse;
      try {
        files = await client.rest.listSessionFiles(session.id, { perPage: 100 });
      } catch (error) {
        this.output.appendLine(
          `Agent Harbor chat sessions could not list files for ${session.id}: ${serializeError(error)}`,
        );
        continue;
      }
      if (files.items.length === 0) {
        continue;
      }
      const branchId = await resolveSessionBranchId(client, session);
      if (branchId === undefined) {
        continue;
      }
      for (const file of files.items) {
        const originalUri =
          file.status === 'added' ? undefined : originalResourceUri(branchId, session.id, file);
        const modifiedUri = file.status === 'deleted' ? undefined : workspaceFileUri(session, file);
        byKey.set(`${session.id}:${file.path}`, {
          path: file.path,
          status: file.status,
          branchId,
          sessionId: session.id,
          uri: (
            modifiedUri ??
            originalUri ??
            modifiedResourceUri(branchId, session.id, file)
          ).toString(),
          ...(originalUri !== undefined ? { originalUri: originalUri.toString() } : {}),
          ...(modifiedUri !== undefined ? { modifiedUri: modifiedUri.toString() } : {}),
          insertions: file.linesAdded,
          deletions: file.linesRemoved,
          baseSnapshotId: file.baseSnapshot.id,
          snapshotId: file.snapshot.id,
        });
      }
    }
    return Array.from(byKey.values()).sort((left, right) => {
      return (
        String(left.path ?? '').localeCompare(String(right.path ?? '')) ||
        String(left.sessionId ?? '').localeCompare(String(right.sessionId ?? ''))
      );
    });
  }

  private async daemonClient(): Promise<AgentHarborDaemonClient> {
    let diagnostics = this.daemonApi.getDiagnostics();
    if (diagnostics.status !== 'connected' || !diagnostics.endpoint) {
      diagnostics = await this.daemonApi.refreshDaemonStatus();
    }
    if (diagnostics.status !== 'connected' || !diagnostics.endpoint) {
      throw new Error(diagnostics.lastError ?? 'Agent Harbor daemon is not connected');
    }
    return createDaemonClient(diagnostics.endpoint);
  }
}

class AgentHarborChatSessionContentProvider implements vscode.ChatSessionContentProvider {
  constructor(private readonly controller: AgentHarborChatSessionsController) {}

  provideChatSessionContent(resource: vscode.Uri): Promise<vscode.ChatSession> {
    return this.controller.provideChatSessionContent(resource);
  }
}
