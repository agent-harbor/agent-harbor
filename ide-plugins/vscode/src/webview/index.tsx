/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import type { ActivityCard } from '@agent-harbor/webui-shared/viewmodel/activity-timeline-vm';
import { ActiveTasksAccordionVM } from '@agent-harbor/webui-shared/viewmodel/active-tasks-accordion-vm';
import {
  ModifiedFilesVM,
  type ModifiedFileEntry,
  type FileStatus,
} from '@agent-harbor/webui-shared/viewmodel/modified-files-vm';
import {
  DraftTaskEntryVM,
  type DraftTaskEntryFormState,
  type DraftTaskEntryLaunchDefaults,
  type DraftTaskEntryMode,
} from '@agent-harbor/webui-shared/viewmodel/draft-card-vm';
import {
  ReplyInputVM,
  type ReplyInputMode,
} from '@agent-harbor/webui-shared/viewmodel/reply-input-vm';
import { convertSessionEventToCard } from '@agent-harbor/webui-shared/hooks/useActivityTimeline';
import type {
  CreateTaskRequest,
  CreateTaskResponse,
  FeedbackListResponse,
  FeedbackResponseItem,
  RespondToFeedbackRequest,
  SessionEvent,
  CreateAgentHarborFsShareResponse,
} from '@agent-harbor/webui-shared/api';
import { createEffect, createMemo, createSignal, For, onCleanup, onMount, Show } from 'solid-js';
import { render } from 'solid-js/web';

import { createAgentHarborWebviewBridge, type SidebarPersistedState } from './api-bridge.js';
import { FeedbackBanner } from './feedback-banner.js';
import { createShareTaskRequest } from './share-task.js';
import { TaskStatusLabel, webviewTaskStatus } from './task-status.js';
import './styles.css';

type SessionStatus =
  | 'queued'
  | 'provisioning'
  | 'running'
  | 'pausing'
  | 'paused'
  | 'resuming'
  | 'stopping'
  | 'stopped'
  | 'completed'
  | 'failed'
  | 'cancelled'
  // The resource-axis terminal states: the work ended with its resources still
  // held (`finished`) or released (`reclaimed`).
  | 'finished'
  | 'reclaimed'
  // A lost execution (host, recorder or agent process gone), dormant and
  // resumable like `stopped`.
  | 'interrupted'
  | string;

interface SidebarSession {
  id: string;
  taskId?: string;
  status: SessionStatus;
  prompt: string;
  createdAt: string;
  parentSessionIds: string[];
  labels: Record<string, string>;
  agentType: string;
  agentCount: number;
  branchId?: string;
  branchPath?: string;
}

interface TaskGroup {
  taskId: string;
  title: string;
  rootSessionId: string;
  sessions: SidebarSession[];
}

interface EventHistoryResponse {
  events: SessionEvent[];
  has_more: boolean;
  oldest_timestamp: number;
  total_count: number;
}

interface TimelineCard {
  id: string;
  type: string;
  sessionId: string;
  timestamp: Date;
  text: string;
  previewUri?: string;
}

interface WorkspaceDefaults {
  workspacePath?: string;
  branch?: string;
  workspaceFolderPath?: string;
  error?: string;
  launch: {
    agentType: string;
    agentVersion: string;
    model: string;
    workingCopyMode: string;
    taskExecutorEngine: string;
    acpStdioLaunchCommand?: DraftTaskEntryLaunchDefaults['acpStdioLaunchCommand'];
    llmProvider?: DraftTaskEntryLaunchDefaults['llmProvider'];
  };
}

type VoiceMode = 'disabled' | 'click-to-talk' | 'hold-to-talk' | 'always-on';

declare global {
  interface Window {
    webkitAudioContext?: typeof AudioContext;
    __agentHarborVoiceFixtureBase64?: string;
    __agentHarborVoiceMode?: VoiceMode;
  }
}

const bridge = createAgentHarborWebviewBridge();
const docsUrl = 'https://docs.agent-harbor.com/editor-support/vscode';
const byteStringKeys = new Set([
  'command',
  'content',
  'description',
  'diff_preview',
  'diffPreview',
  'file_path',
  'filePath',
  'inner_event',
  'innerEvent',
  'last_line',
  'lastLine',
  'message',
  'mount_path',
  'new_path',
  'newPath',
  'old_path',
  'oldPath',
  'output',
  'parent_session_id',
  'parentSessionId',
  'path',
  'provider',
  'stage',
  'stop_reason',
  'stopReason',
  'sub_agent_id',
  'subAgentId',
  'summary',
  'thought',
  'tool_args',
  'tool_name',
  'tool_output',
  'tool_execution_id',
  'toolArgs',
  'toolName',
  'toolOutput',
  'toolExecutionId',
  'working_copy_mode',
  'workingCopyMode',
]);

function asRecord(value: unknown): Record<string, unknown> {
  return value !== null && typeof value === 'object' && !Array.isArray(value)
    ? (value as Record<string, unknown>)
    : {};
}

function stringValue(value: unknown, fallback = ''): string {
  if (typeof value === 'string' && value.length > 0) {
    return value;
  }
  if (
    Array.isArray(value) &&
    value.every(item => Number.isInteger(item) && item >= 0 && item <= 255)
  ) {
    const decoded = new TextDecoder().decode(Uint8Array.from(value));
    return decoded.length > 0 ? decoded : fallback;
  }
  return fallback;
}

function parseDecodedValue(value: string): unknown {
  const trimmed = value.trim();
  if (!trimmed || !['{', '[', '"'].includes(trimmed[0]!)) {
    return value;
  }
  try {
    return normalizeEventValue(JSON.parse(trimmed));
  } catch {
    return value;
  }
}

function normalizeEventValue(value: unknown, key?: string): unknown {
  if (Array.isArray(value)) {
    if (
      key !== undefined &&
      byteStringKeys.has(key) &&
      value.every(item => Number.isInteger(item) && item >= 0 && item <= 255)
    ) {
      return parseDecodedValue(new TextDecoder().decode(Uint8Array.from(value)));
    }
    return value.map(item => normalizeEventValue(item));
  }

  if (value !== null && typeof value === 'object') {
    const normalized: Record<string, unknown> = {};
    for (const [childKey, childValue] of Object.entries(value as Record<string, unknown>)) {
      normalized[childKey] = normalizeEventValue(childValue, childKey);
    }
    return normalized;
  }

  return value;
}

function normalizeSessionEvent(event: SessionEvent): SessionEvent {
  return normalizeEventValue(event) as SessionEvent;
}

function optionalString(value: unknown): string | undefined {
  return typeof value === 'string' && value.length > 0 ? value : undefined;
}

function numberValue(value: unknown, fallback: number): number {
  return typeof value === 'number' && Number.isFinite(value) ? value : fallback;
}

function normalizeLabels(raw: unknown): Record<string, string> {
  const labels = asRecord(raw);
  const normalized: Record<string, string> = {};
  for (const [key, value] of Object.entries(labels)) {
    if (typeof value === 'string') {
      normalized[key] = value;
    }
  }
  return normalized;
}

function normalizeSession(rawSession: unknown): SidebarSession {
  const raw = asRecord(rawSession);
  const task = asRecord(raw['task']);
  const agent = asRecord(raw['agent']);
  const nestedAgent = asRecord(agent['agent']);
  const workspace = asRecord(raw['workspace']);

  const id = stringValue(raw['id']);
  const labels = {
    ...normalizeLabels(raw['labels']),
    ...normalizeLabels(task['labels']),
  };
  const prompt = stringValue(raw['prompt'], stringValue(task['prompt'], id));
  const taskId =
    optionalString(task['id']) ??
    optionalString(task['task_id']) ??
    optionalString(raw['taskId']) ??
    optionalString(raw['task_id']);
  const createdAt = stringValue(
    raw['createdAt'],
    stringValue(raw['created_at'], stringValue(raw['started_at'], new Date().toISOString())),
  );
  const parentIds = Array.isArray(raw['parentSessionIds'])
    ? raw['parentSessionIds'].filter((value): value is string => typeof value === 'string')
    : [];
  const agentType = stringValue(
    agent['type'],
    stringValue(nestedAgent['software'], stringValue(nestedAgent['type'], 'agent')),
  );

  const normalized: SidebarSession = {
    id,
    ...(taskId !== undefined ? { taskId } : {}),
    status: stringValue(raw['status'], 'queued'),
    prompt,
    createdAt,
    parentSessionIds: parentIds,
    labels,
    agentType,
    agentCount: numberValue(agent['count'], 1),
  };
  const branchId =
    optionalString(raw['agentharborfsBranchId']) ??
    optionalString(raw['agentharborfs_branch_id']) ??
    optionalString(labels['agentHarbor.branchId']) ??
    optionalString(labels['agentHarborBranchId']) ??
    optionalString(labels['branchId']) ??
    optionalString(labels['branch_id']);
  if (branchId !== undefined) {
    normalized.branchId = branchId;
  }
  const branchPath =
    optionalString(workspace['mountPath']) ??
    optionalString(workspace['mount_path']) ??
    optionalString(raw['workspacePath']) ??
    optionalString(raw['workspace_path']);
  if (branchPath !== undefined) {
    normalized.branchPath = branchPath;
  }
  return normalized;
}

function timestampOf(event: SessionEvent): number {
  const record = event as unknown as Record<string, unknown>;
  const ts = record['ts'];
  if (typeof ts === 'string') {
    const parsed = Date.parse(ts);
    return Number.isFinite(parsed) ? parsed : 0;
  }
  const timestamp = record['timestamp'];
  if (typeof timestamp === 'number' && Number.isFinite(timestamp)) {
    return timestamp > 0 && timestamp < 10_000_000_000 ? timestamp * 1000 : timestamp;
  }
  return 0;
}

function eventDate(event: SessionEvent): Date {
  const timestamp = timestampOf(event);
  return new Date(timestamp > 0 ? timestamp : Date.now());
}

function validDate(value: unknown): value is Date {
  return value instanceof Date && Number.isFinite(value.getTime());
}

function eventForSharedTimeline(event: SessionEvent, fallbackSessionId: string): SessionEvent {
  const record = { ...(event as unknown as Record<string, unknown>) };
  if (typeof record['sessionId'] !== 'string' || record['sessionId'].length === 0) {
    record['sessionId'] = fallbackSessionId;
  }
  if (typeof record['ts'] !== 'string' || !Number.isFinite(Date.parse(record['ts']))) {
    record['ts'] = eventDate(event).toISOString();
  }
  return record as unknown as SessionEvent;
}

function eventSessionId(event: SessionEvent, fallback: string): string {
  return stringValue((event as unknown as Record<string, unknown>)['sessionId'], fallback);
}

function encodePathSegments(value: string): string {
  return value.split('/').map(encodeURIComponent).join('/');
}

function normalizeAgentHarborFsUri(value: string): string {
  try {
    const parsed = new URL(value);
    if (parsed.protocol !== 'agentharborfs:') {
      return value;
    }
    if (parsed.hostname === 'branches') {
      const pathSegments = parsed.pathname.split('/').filter(Boolean);
      const branchId = pathSegments.shift();
      if (branchId !== undefined) {
        return `agentharborfs://${encodeURIComponent(branchId)}/${pathSegments
          .map(segment => encodeURIComponent(decodeURIComponent(segment)))
          .join('/')}`;
      }
    }
  } catch {
    return value;
  }
  return value;
}

function agentHarborFsUriFromText(text: string): string | undefined {
  const match = /\bagentharborfs:\/\/[^\s)>'"]+/.exec(text);
  return match?.[0] ? normalizeAgentHarborFsUri(match[0]) : undefined;
}

function filePathFromCardText(text: string): string | undefined {
  const match = /(?:^|\s)([A-Za-z0-9._@/-]+\.[A-Za-z0-9][A-Za-z0-9._-]*)(?:\s|$|,)/.exec(text);
  return match?.[1];
}

function previewUriForCard(
  card: Omit<TimelineCard, 'previewUri'>,
  session: SidebarSession,
): string | undefined {
  const explicit = agentHarborFsUriFromText(card.text);
  if (explicit !== undefined) {
    return explicit;
  }
  if (card.type !== 'edited' || session.branchId === undefined) {
    return undefined;
  }
  const filePath = filePathFromCardText(card.text);
  if (filePath === undefined) {
    return undefined;
  }
  return `agentharborfs://${encodeURIComponent(session.branchId)}/${encodePathSegments(filePath)}`;
}

function withPreviewUri(
  card: Omit<TimelineCard, 'previewUri'>,
  session: SidebarSession,
): TimelineCard {
  const previewUri = previewUriForCard(card, session);
  if (previewUri === undefined) {
    return card;
  }
  return { ...card, previewUri };
}

function eventKey(event: SessionEvent, fallbackSessionId: string): string {
  return [
    eventSessionId(event, fallbackSessionId),
    (event as unknown as Record<string, unknown>)['type'] ?? 'event',
    timestampOf(event),
    stableHash(stableJson(event)),
  ].join(':');
}

function stableJson(value: unknown): string {
  if (Array.isArray(value)) {
    return `[${value.map(stableJson).join(',')}]`;
  }

  if (value !== null && typeof value === 'object') {
    const record = value as Record<string, unknown>;
    return `{${Object.keys(record)
      .sort()
      .map(key => `${JSON.stringify(key)}:${stableJson(record[key])}`)
      .join(',')}}`;
  }

  return JSON.stringify(value) ?? 'undefined';
}

function stableHash(value: string): string {
  let hash = 2166136261;
  for (let index = 0; index < value.length; index += 1) {
    hash ^= value.charCodeAt(index);
    hash = Math.imul(hash, 16777619);
  }
  return (hash >>> 0).toString(36);
}

function latestStatusFromEvents(session: SidebarSession, events: SessionEvent[]): string {
  let status = session.status;
  for (const event of events) {
    const record = event as unknown as Record<string, unknown>;
    if (record['type'] === 'status' && typeof record['status'] === 'string') {
      status = record['status'];
    }
  }
  return status;
}

function statusHistoryForGroup(
  group: TaskGroup,
  eventsBySession: Map<string, SessionEvent[]>,
): string {
  const statuses = new Set<string>();
  for (const session of group.sessions) {
    statuses.add(session.status);
    for (const event of eventsBySession.get(session.id) ?? []) {
      const record = event as unknown as Record<string, unknown>;
      if (record['type'] === 'status' && typeof record['status'] === 'string') {
        statuses.add(record['status']);
      }
    }
  }
  return Array.from(statuses).join(' ');
}

function rootSessionFor(
  session: SidebarSession,
  byId: Map<string, SidebarSession>,
): SidebarSession {
  let current = session;
  const seen = new Set<string>();
  while (current.parentSessionIds.length > 0 && !seen.has(current.id)) {
    seen.add(current.id);
    const parent = byId.get(current.parentSessionIds[0]!);
    if (!parent) {
      break;
    }
    current = parent;
  }
  return current;
}

function titleFromRoot(root: SidebarSession): string {
  return (
    root.labels['agentHarbor.taskTitle'] ??
    root.labels['agentHarborTaskTitle'] ??
    root.labels['taskTitle'] ??
    root.labels['title'] ??
    root.prompt.split(/\r?\n/, 1)[0]?.replace(/^Editor M\d+ manager kickoff:\s*/i, '') ??
    root.id
  );
}

function taskIdFromRoot(root: SidebarSession): string {
  return (
    root.taskId ??
    root.labels['agentHarbor.taskId'] ??
    root.labels['agentHarborTaskId'] ??
    root.labels['taskId'] ??
    root.labels['task_id'] ??
    root.id
  );
}

function buildTaskGroups(sessions: SidebarSession[]): TaskGroup[] {
  const byId = new Map(sessions.map(session => [session.id, session]));
  const groups = new Map<string, TaskGroup>();
  for (const session of sessions) {
    const root = rootSessionFor(session, byId);
    const taskId = taskIdFromRoot(root);
    let group = groups.get(taskId);
    if (!group) {
      group = {
        taskId,
        title: titleFromRoot(root),
        rootSessionId: root.id,
        sessions: [],
      };
      groups.set(taskId, group);
    }
    group.sessions.push(session);
  }

  return Array.from(groups.values()).map(group => ({
    ...group,
    sessions: group.sessions.sort((left, right) => left.createdAt.localeCompare(right.createdAt)),
  }));
}

function summarizeContent(value: unknown): string {
  const record = asRecord(value);
  if (typeof record['text'] === 'string') return record['text'];
  if (typeof record['message'] === 'string') return record['message'];
  if (typeof record['summary'] === 'string') return record['summary'];
  if (typeof record['command'] === 'string') {
    const output =
      typeof record['output'] === 'string' && record['output'] ? ` ${record['output']}` : '';
    return `${record['command']}${output}`;
  }
  if (Array.isArray(record['files'])) {
    return record['files']
      .map(file => stringValue(asRecord(file)['path']))
      .filter(Boolean)
      .join(', ');
  }
  if (Array.isArray(record['accomplishments'])) {
    return record['accomplishments'].filter(item => typeof item === 'string').join(', ');
  }
  return JSON.stringify(value);
}

function fallbackCard(event: SessionEvent, session: SidebarSession): TimelineCard | null {
  const record = event as unknown as Record<string, unknown>;
  const type = stringValue(record['type'], 'event');
  if (type === 'status') {
    return null;
  }
  const text =
    stringValue(record['message']) ||
    stringValue(record['stage']) ||
    stringValue(record['content']) ||
    stringValue(record['path']) ||
    stringValue(record['file_path']) ||
    JSON.stringify(event);
  const card: Omit<TimelineCard, 'previewUri'> = {
    id: `event-${eventKey(event, session.id)}`,
    type: type === 'log' ? 'thought' : type,
    sessionId: eventSessionId(event, session.id),
    timestamp: eventDate(event),
    text,
  };
  return withPreviewUri(card, session);
}

function toTimelineCard(event: SessionEvent, session: SidebarSession): TimelineCard | null {
  const sharedEvent = eventForSharedTimeline(event, session.id);
  const sharedCard: ActivityCard | null = convertSessionEventToCard(sharedEvent);
  if (sharedCard) {
    const card: Omit<TimelineCard, 'previewUri'> = {
      id: sharedCard.id,
      type: sharedCard.type,
      sessionId: eventSessionId(event, session.id),
      timestamp: validDate(sharedCard.timestamp) ? sharedCard.timestamp : eventDate(event),
      text: summarizeContent(sharedCard.content),
    };
    return withPreviewUri(card, session);
  }
  return fallbackCard(event, session);
}

function fileStatusFromEvent(event: SessionEvent): FileStatus {
  const record = event as unknown as Record<string, unknown>;
  const diffPreview = stringValue(record['diff_preview']);
  if (diffPreview.startsWith('deleted') || diffPreview.includes('\n--- /dev/null')) {
    return 'deleted';
  }
  if (diffPreview.includes('\n+++ /dev/null')) {
    return 'deleted';
  }
  return 'modified';
}

function modifiedFilesFromEvents(events: SessionEvent[]): ModifiedFileEntry[] {
  const files = new Map<string, ModifiedFileEntry>();
  for (const sourceEvent of events) {
    const innerEvent = asRecord(sourceEvent)['innerEvent'] ?? asRecord(sourceEvent)['inner_event'];
    const candidateEvents =
      typeof asRecord(innerEvent)['type'] === 'string'
        ? [sourceEvent, innerEvent as SessionEvent]
        : [sourceEvent];

    for (const event of candidateEvents) {
      const record = event as unknown as Record<string, unknown>;
      const type = record['type'];
      const path = stringValue(record['file_path'], stringValue(record['path']));
      if ((type !== 'file_edit' && type !== 'diff') || !path) {
        continue;
      }
      const existing = files.get(path);
      const linesAdded = numberValue(record['lines_added'], 0);
      const linesRemoved = numberValue(record['lines_removed'], 0);
      files.set(path, {
        id: path,
        path,
        status: existing?.status ?? fileStatusFromEvent(event),
        linesAdded: (existing?.linesAdded ?? 0) + linesAdded,
        linesRemoved: (existing?.linesRemoved ?? 0) + linesRemoved,
      });
    }
  }
  return Array.from(files.values());
}

function channelRoutingIndicatorFromEvents(events: SessionEvent[]): string | undefined {
  let route: string | undefined;
  for (const event of events) {
    const record = event as unknown as Record<string, unknown>;
    const message =
      stringValue(record['message']) ||
      stringValue(record['tool_output']) ||
      stringValue(record['toolOutput']) ||
      stringValue(record['content']) ||
      JSON.stringify(normalizeEventValue(event));
    const match =
      /presence change:.*active_channel: "([^"]+)"/.exec(message) ??
      /notification_route=([\w-]+)/.exec(message);
    if (match?.[1]) {
      route = match[1];
    }
  }
  return route === undefined ? undefined : `Notifications routed to: ${capitalize(route)}`;
}

function capitalize(value: string): string {
  return value.length === 0 ? value : `${value[0]!.toUpperCase()}${value.slice(1)}`;
}

function selectedSessionFor(group: TaskGroup | undefined): string | undefined {
  if (!group) {
    return undefined;
  }
  return (
    group.sessions.find(session => session.id === group.rootSessionId)?.id ?? group.sessions[0]?.id
  );
}

function branchPathForGroup(group: TaskGroup): string | undefined {
  return (
    group.sessions.find(session => session.id === group.rootSessionId)?.branchPath ??
    group.sessions.find(session => session.branchPath !== undefined)?.branchPath
  );
}

function branchIdForGroup(group: TaskGroup): string | undefined {
  return (
    group.sessions.find(session => session.id === group.rootSessionId)?.branchId ??
    group.sessions.find(session => session.branchId !== undefined)?.branchId
  );
}

function initialTaskEntryState(): DraftTaskEntryFormState {
  return {
    prompt: '',
    workspacePath: '',
    branch: '',
    agentType: 'claude',
    agentVersion: 'latest',
    model: 'sonnet',
    agentCount: 1,
  };
}

function taskExecutorFromEngine(engine: string): CreateTaskRequest['taskExecutor'] {
  return engine === 'native' ? { engine: 'native' } : { engine: 'agent-harbor' };
}

function App() {
  const restored = bridge.getState();
  const [sessions, setSessions] = createSignal<SidebarSession[]>([]);
  const [eventsBySession, setEventsBySession] = createSignal(new Map<string, SessionEvent[]>());
  const [historyTotalsBySession, setHistoryTotalsBySession] = createSignal(
    new Map<string, number>(),
  );
  const [knownTaskIdsBySession, setKnownTaskIdsBySession] = createSignal(new Map<string, string>());
  const [feedbackByTask, setFeedbackByTask] = createSignal(
    new Map<string, FeedbackResponseItem[]>(),
  );
  const [replyDraft, setReplyDraft] = createSignal('');
  const [replyMode, setReplyMode] = createSignal<ReplyInputMode>('single-line');
  const [isSubmittingReply, setIsSubmittingReply] = createSignal(false);
  const [isRecordingVoice, setIsRecordingVoice] = createSignal(false);
  const [voiceMode, setVoiceMode] = createSignal<VoiceMode>(
    window.__agentHarborVoiceMode ?? 'click-to-talk',
  );
  const [alwaysOnStreamId, setAlwaysOnStreamId] = createSignal<string | undefined>();
  const [replyError, setReplyError] = createSignal<string | undefined>();
  const [mode, setMode] = createSignal<DraftTaskEntryMode>(restored.mode ?? 'timeline');
  const [newTaskForm, setNewTaskForm] =
    createSignal<DraftTaskEntryFormState>(initialTaskEntryState());
  const [taskEntryDefaults, setTaskEntryDefaults] = createSignal<DraftTaskEntryLaunchDefaults>({});
  const [taskEntryError, setTaskEntryError] = createSignal<string | undefined>();
  const [workspaceDefaultsError, setWorkspaceDefaultsError] = createSignal<string | undefined>();
  const [isCreatingTask, setIsCreatingTask] = createSignal(false);
  const [selectedTaskId, setSelectedTaskId] = createSignal<string | undefined>(
    restored.selectedTaskId,
  );
  const [selectedSessionId, setSelectedSessionId] = createSignal<string | undefined>(
    restored.selectedSessionId,
  );
  const [activeTasksExpanded, setActiveTasksExpanded] = createSignal(true);
  const [diagnostics, setDiagnostics] = createSignal<unknown>();
  const [error, setError] = createSignal<string | undefined>();
  const [lastAgentHarborFsPreviewUri, setLastAgentHarborFsPreviewUri] = createSignal('');
  const [lastAgentHarborFsPreviewStatus, setLastAgentHarborFsPreviewStatus] = createSignal('');
  const [lastAgentHarborFsPreviewError, setLastAgentHarborFsPreviewError] = createSignal('');
  const [lastShareTaskId, setLastShareTaskId] = createSignal('');
  const [lastShareStatus, setLastShareStatus] = createSignal('');
  const [isRefreshing, setIsRefreshing] = createSignal(false);
  const [sseEventCount, setSseEventCount] = createSignal(0);
  const subscriptions = new Map<string, () => void>();
  let timelineElement: HTMLDivElement | undefined;
  let refreshTimer: ReturnType<typeof setInterval> | undefined;

  const taskGroups = createMemo(() => buildTaskGroups(sessions()));
  const taskInputs = createMemo(() =>
    taskGroups().map(group => ({
      taskId: group.taskId,
      title: group.title,
      updatedAt: group.sessions[group.sessions.length - 1]?.createdAt ?? new Date().toISOString(),
      sessions: group.sessions.map(session => ({
        sessionId: session.id,
        status: latestStatusFromEvents(session, eventsBySession().get(session.id) ?? []),
        events: eventsBySession().get(session.id) ?? [],
      })),
    })),
  );
  const accordion = createMemo(() => new ActiveTasksAccordionVM({ tasks: taskInputs() }));
  const orderedTaskGroups = createMemo(() => {
    const byTaskId = new Map(taskGroups().map(group => [group.taskId, group]));
    return accordion()
      .items.map(item => byTaskId.get(item.taskId))
      .filter((group): group is TaskGroup => group !== undefined);
  });
  const selectedTask = createMemo(() => {
    const groups = orderedTaskGroups();
    const selectedId = selectedTaskId();
    if (selectedId !== undefined) {
      return groups.find(group => group.taskId === selectedId);
    }
    return groups[0];
  });
  const selectedTaskSessionIds = createMemo(
    () => selectedTask()?.sessions.map(session => session.id) ?? [],
  );
  const selectedStreamSessionId = createMemo(() => {
    const selected = selectedSessionId();
    const sessionIds = selectedTaskSessionIds();
    if (selected !== undefined && sessionIds.includes(selected)) {
      return selected;
    }
    return selectedSessionFor(selectedTask());
  });
  const taskEntryVm = createMemo(
    () =>
      new DraftTaskEntryVM({
        state: newTaskForm(),
        defaults: taskEntryDefaults(),
        isSubmitting: isCreatingTask(),
      }),
  );
  const pendingFeedbackForTask = (taskId: string | undefined): FeedbackResponseItem[] =>
    taskId === undefined ? [] : (feedbackByTask().get(taskId) ?? []);
  const selectedTaskFeedback = createMemo(() => pendingFeedbackForTask(selectedTask()?.taskId));
  const replyInputVm = createMemo(
    () =>
      new ReplyInputVM({
        pendingFeedback: selectedTaskFeedback(),
        draft: replyDraft(),
        mode: replyMode(),
        isSubmitting: isSubmittingReply(),
        ...(selectedTask() !== undefined
          ? {
              task: {
                taskId: selectedTask()!.taskId,
                taskTitle: selectedTask()!.title,
              },
            }
          : {}),
      }),
  );
  const selectedTaskEvents = createMemo(() => {
    const group = selectedTask();
    if (!group) {
      return [];
    }
    const streamSessionId = selectedStreamSessionId();
    const sessions =
      streamSessionId === undefined
        ? group.sessions
        : group.sessions.filter(session => session.id === streamSessionId);
    return sessions
      .flatMap(session => eventsBySession().get(session.id) ?? [])
      .sort((left, right) => timestampOf(left) - timestampOf(right));
  });
  const selectedTaskEventCount = createMemo(() => {
    const group = selectedTask();
    if (!group) {
      return 0;
    }
    const historyTotals = historyTotalsBySession();
    const streamSessionId = selectedStreamSessionId();
    const sessions =
      streamSessionId === undefined
        ? group.sessions
        : group.sessions.filter(session => session.id === streamSessionId);
    const historyTotal = sessions.reduce(
      (total, session) => total + (historyTotals.get(session.id) ?? 0),
      0,
    );
    return Math.max(selectedTaskEvents().length, historyTotal);
  });
  const timelineCards = createMemo(() => {
    const selected = selectedTask();
    const groups = taskGroups();
    const cards: TimelineCard[] = [];
    const seen = new Set<string>();
    for (const group of groups) {
      const isSelected = group.taskId === selected?.taskId;
      const selectedStream = isSelected ? selectedStreamSessionId() : undefined;
      for (const session of group.sessions) {
        if (selectedStream !== undefined && session.id !== selectedStream) {
          continue;
        }
        for (const event of eventsBySession().get(session.id) ?? []) {
          const card = toTimelineCard(event, session);
          if (card === null) {
            continue;
          }
          if (!isSelected && card.previewUri === undefined) {
            continue;
          }
          if (seen.has(card.id)) {
            continue;
          }
          seen.add(card.id);
          cards.push(card);
        }
      }
    }
    return cards.sort((left, right) => left.timestamp.getTime() - right.timestamp.getTime());
  });
  const modifiedFilesVm = createMemo(
    () => new ModifiedFilesVM({ files: modifiedFilesFromEvents(selectedTaskEvents()) }),
  );
  const channelRoutingIndicator = createMemo(() =>
    channelRoutingIndicatorFromEvents(selectedTaskEvents()),
  );

  const persistState = (patch: Partial<SidebarPersistedState>) => {
    bridge.setState({
      ...bridge.getState(),
      selectedTaskId: selectedTaskId(),
      selectedSessionId: selectedSessionId(),
      timelineScrollTop: timelineElement?.scrollTop,
      mode: mode(),
      ...patch,
    });
  };

  const mergeEvents = (sessionId: string, incoming: SessionEvent[]) => {
    if (incoming.length === 0) {
      return;
    }
    setEventsBySession(previous => {
      const next = new Map(previous);
      const existing = next.get(sessionId) ?? [];
      const byKey = new Map(existing.map(event => [eventKey(event, sessionId), event]));
      for (const event of incoming.map(normalizeSessionEvent)) {
        byKey.set(eventKey(event, sessionId), event);
      }
      next.set(
        sessionId,
        Array.from(byKey.values()).sort((left, right) => timestampOf(left) - timestampOf(right)),
      );
      return next;
    });
  };

  const ensureHistoryAndSse = async (session: SidebarSession) => {
    try {
      const history = await bridge.request<EventHistoryResponse>(
        'getSessionEventsHistory',
        session.id,
        200,
      );
      setHistoryTotalsBySession(previous => {
        const next = new Map(previous);
        next.set(session.id, history.total_count);
        return next;
      });
      mergeEvents(session.id, [...history.events].reverse());
    } catch (historyError) {
      console.warn('[Agent Harbor] failed to load session event history', historyError);
    }

    if (!subscriptions.has(session.id)) {
      const unsubscribe = bridge.subscribeToSessionEvents(session.id, event => {
        setSseEventCount(count => count + 1);
        mergeEvents(session.id, [event]);
      });
      subscriptions.set(session.id, unsubscribe);
    }
  };

  const refreshFeedbackForTasks = async (groups: TaskGroup[]) => {
    const taskIds = Array.from(new Set(groups.map(group => group.taskId).filter(Boolean)));
    const entries = await Promise.all(
      taskIds.map(async taskId => {
        try {
          const response = await bridge.request<FeedbackListResponse>('listFeedback', taskId, {
            status: 'pending',
          });
          return [taskId, response.items] as const;
        } catch (feedbackError) {
          console.warn('[Agent Harbor] failed to load feedback for task', taskId, feedbackError);
          return [taskId, [] as FeedbackResponseItem[]] as const;
        }
      }),
    );
    setFeedbackByTask(new Map(entries));
  };

  const refreshSessions = async () => {
    setIsRefreshing(true);
    try {
      const response = await bridge.request<{ items: unknown[] }>('listSessions', { perPage: 100 });
      const knownTaskIds = knownTaskIdsBySession();
      const normalized = response.items
        .map(normalizeSession)
        .filter(session => session.id)
        .map(session => {
          const taskId = session.taskId ?? knownTaskIds.get(session.id);
          return taskId === undefined ? session : { ...session, taskId };
        });
      setSessions(normalized);
      await Promise.all(normalized.map(ensureHistoryAndSse));
      await refreshFeedbackForTasks(buildTaskGroups(normalized));
      setError(undefined);
    } catch (refreshError) {
      setError(refreshError instanceof Error ? refreshError.message : String(refreshError));
    } finally {
      setIsRefreshing(false);
    }
  };

  onMount(() => {
    const removeDiagnostics = bridge.onDiagnostics(setDiagnostics);
    const removeSelectTask = bridge.onSelectTask(taskId => {
      setSelectedTaskId(taskId);
      setActiveTasksExpanded(true);
      setMode('timeline');
      persistState({ selectedTaskId: taskId, mode: 'timeline' });
    });
    bridge.ready();
    void bridge
      .request('getVoiceMode')
      .then(mode => {
        if (
          mode === 'disabled' ||
          mode === 'click-to-talk' ||
          mode === 'hold-to-talk' ||
          mode === 'always-on'
        ) {
          setVoiceMode(window.__agentHarborVoiceMode ?? mode);
        }
      })
      .catch(() => undefined);
    void refreshSessions();
    refreshTimer = setInterval(() => void refreshSessions(), 500);
    requestAnimationFrame(() => {
      if (timelineElement && restored.timelineScrollTop !== undefined) {
        timelineElement.scrollTop = restored.timelineScrollTop;
      }
    });
    onCleanup(removeDiagnostics);
    onCleanup(removeSelectTask);
  });

  onCleanup(() => {
    if (refreshTimer) {
      clearInterval(refreshTimer);
    }
    for (const unsubscribe of subscriptions.values()) {
      unsubscribe();
    }
    subscriptions.clear();
  });

  createEffect(() => {
    const currentTask = selectedTask();
    if (currentTask && currentTask.taskId !== selectedTaskId()) {
      setSelectedTaskId(currentTask.taskId);
    }
    const currentSession = selectedSessionId();
    const nextSession = selectedStreamSessionId();
    if (nextSession && currentSession !== nextSession) {
      setSelectedSessionId(nextSession);
    }
  });

  createEffect(() => {
    persistState({});
  });

  const selectTask = (group: TaskGroup) => {
    const nextSession = selectedSessionFor(group);
    setSelectedTaskId(group.taskId);
    setSelectedSessionId(nextSession);
    persistState({ selectedTaskId: group.taskId, selectedSessionId: nextSession });
  };

  const selectStream = (sessionId: string) => {
    setSelectedSessionId(sessionId);
    persistState({ selectedSessionId: sessionId });
  };

  const focusOrOpenTaskBranch = async (group: TaskGroup, forceNewWindow = false) => {
    selectTask(group);
    const branchPath = branchPathForGroup(group);
    if (branchPath === undefined) {
      setError(`Task ${group.taskId} does not have a branch workspace path`);
      return;
    }
    try {
      await bridge.request('focusOrOpenTaskBranch', {
        taskId: selectedSessionFor(group) ?? group.taskId,
        branchPath,
        branchId: branchIdForGroup(group),
        forceNewWindow,
      });
      setError(undefined);
    } catch (openError) {
      setError(openError instanceof Error ? openError.message : String(openError));
    }
  };

  const openAgentHarborFsPreview = async (card: TimelineCard) => {
    if (card.previewUri === undefined) {
      return;
    }
    setLastAgentHarborFsPreviewUri(card.previewUri);
    setLastAgentHarborFsPreviewStatus('pending');
    setLastAgentHarborFsPreviewError('');
    try {
      await bridge.request('openAgentHarborFsPreview', { uri: card.previewUri });
      setLastAgentHarborFsPreviewStatus('opened');
      setError(undefined);
    } catch (openError) {
      const message = openError instanceof Error ? openError.message : String(openError);
      setLastAgentHarborFsPreviewStatus('failed');
      setLastAgentHarborFsPreviewError(message);
      setError(message);
    }
  };

  // A stopped or interrupted task's status, by the chat-sessions rules, with
  // the shared accordion's status for every other task.
  const taskStatusFor = (group: TaskGroup, fallbackStatus: string) =>
    webviewTaskStatus(
      group.taskId,
      group.sessions.map(session => ({
        id: session.id,
        status: latestStatusFromEvents(session, eventsBySession().get(session.id) ?? []),
        createdAt: session.createdAt,
      })),
      fallbackStatus,
    );

  // The extension runs the resume command, which reports the outcome itself
  // (refusal, confirmation or an unconfirmed request) and refreshes.
  const [resumingTaskId, setResumingTaskId] = createSignal('');
  const resumeTask = async (taskId: string) => {
    setResumingTaskId(taskId);
    try {
      await bridge.request('resumeTask', taskId);
    } catch (error) {
      console.error('Agent Harbor resume request failed', error);
    } finally {
      setResumingTaskId('');
    }
  };

  const shareTask = async (group: TaskGroup) => {
    selectTask(group);
    const request = createShareTaskRequest(group);
    if (request === undefined) {
      setLastShareTaskId(group.taskId);
      setLastShareStatus('failed');
      setError(`Task ${group.taskId} does not have an AgentHarborFS branch to share`);
      return;
    }
    try {
      setLastShareTaskId(group.taskId);
      setLastShareStatus('creating');
      const response = await bridge.request<CreateAgentHarborFsShareResponse>(
        'createAgentHarborFsShare',
        request,
      );
      await bridge.request('copyTextToClipboard', response.url);
      setLastShareStatus('copied');
      setError(undefined);
    } catch (shareError) {
      setLastShareStatus('failed');
      setError(shareError instanceof Error ? shareError.message : String(shareError));
    }
  };

  const applyWorkspaceDefaults = async () => {
    try {
      const defaults = await bridge.request<WorkspaceDefaults>('resolveWorkspaceDefaults');
      setNewTaskForm(previous => ({
        ...previous,
        workspacePath: defaults.workspacePath ?? previous.workspacePath,
        branch: defaults.branch ?? previous.branch,
        agentType: defaults.launch.agentType,
        agentVersion: defaults.launch.agentVersion,
        model: defaults.launch.model,
      }));
      setTaskEntryDefaults({
        workingCopyMode: defaults.launch.workingCopyMode,
        taskExecutor: taskExecutorFromEngine(defaults.launch.taskExecutorEngine),
        ...(defaults.launch.acpStdioLaunchCommand !== undefined
          ? { acpStdioLaunchCommand: defaults.launch.acpStdioLaunchCommand }
          : {}),
        ...(defaults.launch.llmProvider !== undefined
          ? { llmProvider: defaults.launch.llmProvider }
          : {}),
      });
      setWorkspaceDefaultsError(defaults.error);
    } catch (defaultsError) {
      setWorkspaceDefaultsError(
        defaultsError instanceof Error ? defaultsError.message : String(defaultsError),
      );
    }
  };

  const openTaskEntry = () => {
    setTaskEntryError(undefined);
    setMode('task-entry');
    persistState({ mode: 'task-entry' });
    void applyWorkspaceDefaults();
  };

  const closeTaskEntry = () => {
    setTaskEntryError(undefined);
    setMode('timeline');
    persistState({ mode: 'timeline' });
  };

  const updateTaskEntryField = <K extends keyof DraftTaskEntryFormState>(
    key: K,
    value: DraftTaskEntryFormState[K],
  ) => {
    setNewTaskForm(previous => ({ ...previous, [key]: value }));
  };

  const submitNewTask = async () => {
    const vm = taskEntryVm();
    if (!vm.canSubmit || isCreatingTask()) {
      return;
    }

    setIsCreatingTask(true);
    setTaskEntryError(undefined);
    try {
      const payload = vm.payload;
      const response = await bridge.request<CreateTaskResponse>('createTask', payload);
      const sessionId = response.session_ids[0];
      if (sessionId !== undefined) {
        setKnownTaskIdsBySession(previous => {
          const next = new Map(previous);
          for (const createdSessionId of response.session_ids) {
            next.set(createdSessionId, response.task_id);
          }
          return next;
        });
        setSelectedSessionId(sessionId);
      }
      setSelectedTaskId(response.task_id);
      setMode('timeline');
      persistState({
        mode: 'timeline',
        selectedTaskId: response.task_id,
        selectedSessionId: sessionId,
      });
      await refreshSessions();
    } catch (submitError) {
      setTaskEntryError(submitError instanceof Error ? submitError.message : String(submitError));
    } finally {
      setIsCreatingTask(false);
    }
  };

  const submitFeedbackResponse = async (payload: RespondToFeedbackRequest) => {
    const group = selectedTask();
    const feedback = replyInputVm().snapshot.pendingFeedback;
    if (!group || !feedback || isSubmittingReply()) {
      return;
    }

    setIsSubmittingReply(true);
    setReplyError(undefined);
    try {
      await bridge.request('respondToFeedback', group.taskId, feedback.id, payload);
      setReplyDraft('');
      await refreshFeedbackForTasks([group]);
      await refreshSessions();
    } catch (submitError) {
      setReplyError(submitError instanceof Error ? submitError.message : String(submitError));
    } finally {
      setIsSubmittingReply(false);
    }
  };

  const submitTypedFeedbackResponse = () => {
    const vm = replyInputVm();
    if (!vm.canSubmit) {
      return;
    }
    void submitFeedbackResponse(vm.responsePayload);
  };

  const blobToBase64 = async (blob: Blob): Promise<string> => {
    const buffer = await blob.arrayBuffer();
    let binary = '';
    for (const byte of new Uint8Array(buffer)) {
      binary += String.fromCharCode(byte);
    }
    return btoa(binary);
  };

  const encodeWav = (chunks: Float32Array[], sampleRate: number): Blob => {
    const sampleCount = chunks.reduce((total, chunk) => total + chunk.length, 0);
    const buffer = new ArrayBuffer(44 + sampleCount * 2);
    const view = new DataView(buffer);
    const writeString = (offset: number, value: string) => {
      for (let index = 0; index < value.length; index += 1) {
        view.setUint8(offset + index, value.charCodeAt(index));
      }
    };
    writeString(0, 'RIFF');
    view.setUint32(4, 36 + sampleCount * 2, true);
    writeString(8, 'WAVE');
    writeString(12, 'fmt ');
    view.setUint32(16, 16, true);
    view.setUint16(20, 1, true);
    view.setUint16(22, 1, true);
    view.setUint32(24, sampleRate, true);
    view.setUint32(28, sampleRate * 2, true);
    view.setUint16(32, 2, true);
    view.setUint16(34, 16, true);
    writeString(36, 'data');
    view.setUint32(40, sampleCount * 2, true);
    let offset = 44;
    for (const chunk of chunks) {
      for (const sample of chunk) {
        const clamped = Math.max(-1, Math.min(1, sample));
        view.setInt16(offset, clamped < 0 ? clamped * 0x8000 : clamped * 0x7fff, true);
        offset += 2;
      }
    }
    return new Blob([buffer], { type: 'audio/wav' });
  };

  const recordVoiceBlob = async (): Promise<Blob> => {
    if (!navigator.mediaDevices?.getUserMedia || typeof MediaRecorder === 'undefined') {
      throw new Error('MediaRecorder is unavailable');
    }
    const stream = await navigator.mediaDevices.getUserMedia({ audio: true });
    const AudioContextCtor = window.AudioContext ?? window.webkitAudioContext;
    if (!AudioContextCtor) {
      throw new Error('AudioContext is unavailable');
    }
    const context = new AudioContextCtor({ sampleRate: 16000 });
    const source = context.createMediaStreamSource(stream);
    const processor = context.createScriptProcessor(4096, 1, 1);
    const pcmChunks: Float32Array[] = [];
    processor.onaudioprocess = event => {
      pcmChunks.push(new Float32Array(event.inputBuffer.getChannelData(0)));
    };
    source.connect(processor);
    processor.connect(context.destination);
    try {
      const recorder = new MediaRecorder(stream);
      const chunks: BlobPart[] = [];
      recorder.addEventListener('dataavailable', event => {
        if (event.data.size > 0) {
          chunks.push(event.data);
        }
      });
      recorder.start(250);
      await new Promise(resolve => setTimeout(resolve, 1600));
      await new Promise<void>((resolve, reject) => {
        recorder.addEventListener('stop', () => resolve(), { once: true });
        recorder.addEventListener('error', event => reject(event), { once: true });
        recorder.stop();
      });
      void chunks;
      return encodeWav(pcmChunks, context.sampleRate);
    } finally {
      processor.disconnect();
      source.disconnect();
      void context.close();
      for (const track of stream.getTracks()) {
        track.stop();
      }
    }
  };

  const submitVoiceFeedbackResponse = async () => {
    const vm = replyInputVm();
    if (!vm.enabled || isRecordingVoice() || isSubmittingReply()) {
      return;
    }
    const mode = window.__agentHarborVoiceMode ?? voiceMode();
    if (mode === 'disabled') {
      setReplyError('Agent Harbor voice input is disabled');
      return;
    }
    setIsRecordingVoice(true);
    setReplyError(undefined);
    try {
      let transcription: { correctedTranscript?: string; transcript?: string };
      const base64Audio =
        window.__agentHarborVoiceFixtureBase64 ?? (await blobToBase64(await recordVoiceBlob()));
      if (mode === 'always-on') {
        const started = (await bridge.request('startAlwaysOnVoice', {
          threshold: 0.02,
          silenceMs: 25,
        })) as { streamId?: string };
        const streamId = started.streamId;
        if (!streamId) {
          throw new Error('always-on voice stream did not return a stream id');
        }
        setAlwaysOnStreamId(streamId);
        try {
          const chunk = (await bridge.request(
            'pushAlwaysOnVoiceChunk',
            streamId,
            base64Audio,
            0,
            true,
          )) as { transcriptions?: { correctedTranscript?: string; transcript?: string }[] };
          transcription = chunk.transcriptions?.[0] ?? {};
        } finally {
          await bridge.request('stopAlwaysOnVoice', streamId);
          setAlwaysOnStreamId(undefined);
        }
      } else {
        transcription = await bridge.request('transcribeVoiceAudio', base64Audio);
      }
      const text = (transcription.correctedTranscript ?? transcription.transcript ?? '').trim();
      if (!text) {
        throw new Error('Voice transcription returned an empty transcript');
      }
      setReplyDraft(text);
      const nextVm = new ReplyInputVM({
        pendingFeedback: selectedTaskFeedback(),
        draft: text,
        mode: replyMode(),
        isSubmitting: false,
        ...(selectedTask() !== undefined
          ? {
              task: {
                taskId: selectedTask()!.taskId,
                taskTitle: selectedTask()!.title,
              },
            }
          : {}),
      });
      await submitFeedbackResponse(nextVm.responsePayload);
    } catch (voiceError) {
      setReplyError(voiceError instanceof Error ? voiceError.message : String(voiceError));
    } finally {
      setIsRecordingVoice(false);
    }
  };

  const selectedAccordionItem = createMemo(() =>
    accordion().items.find(item => item.taskId === selectedTask()?.taskId),
  );

  return (
    <main
      class="ah-sidebar"
      data-testid="agent-harbor-webview-root"
      data-refreshing={isRefreshing() ? 'true' : 'false'}
      data-sidebar-mode={mode()}
      data-agent-harbor-error={error() ?? ''}
      data-agentharborfs-last-preview-uri={lastAgentHarborFsPreviewUri()}
      data-agentharborfs-last-preview-status={lastAgentHarborFsPreviewStatus()}
      data-agentharborfs-last-preview-error={lastAgentHarborFsPreviewError()}
      data-last-share-task-id={lastShareTaskId()}
      data-last-share-status={lastShareStatus()}
    >
      <header class="ah-header" data-testid="sidebar-header">
        <div>
          <h1>Agent Harbor</h1>
          <p data-testid="daemon-state">
            {error() ? 'Disconnected' : diagnostics() ? 'Connected' : 'Connecting'}
          </p>
        </div>
        <div class="ah-header-actions">
          <a class="ah-docs-link" href={docsUrl} target="_blank" rel="noreferrer">
            Docs
          </a>
          <button
            data-testid="sidebar-new-task"
            type="button"
            title="New Task"
            disabled={mode() === 'task-entry'}
            onClick={openTaskEntry}
          >
            New Task
          </button>
        </div>
      </header>

      <Show
        when={mode() === 'task-entry'}
        fallback={
          <>
            <section class="ah-accordion" data-testid="active-tasks-accordion">
              <button
                class="ah-section-title ah-accordion-toggle"
                type="button"
                aria-expanded={activeTasksExpanded()}
                aria-controls="active-tasks-panel"
                data-testid="active-tasks-toggle"
                onClick={() => setActiveTasksExpanded(expanded => !expanded)}
              >
                <span>Active Tasks</span>
                <span data-testid="active-task-total">{accordion().counts.total}</span>
              </button>
              <Show when={activeTasksExpanded()}>
                <div id="active-tasks-panel" data-testid="active-tasks-panel">
                  <div class="ah-counts" data-testid="active-task-counts">
                    <span data-status="blocked">{accordion().counts.blocked} blocked</span>
                    <span data-status="running">{accordion().counts.running} running</span>
                    <span data-status="queued">{accordion().counts.queued} queued</span>
                    <span data-status="completed">{accordion().counts.completed} completed</span>
                  </div>
                  <Show
                    when={orderedTaskGroups().length > 0}
                    fallback={<p class="ah-empty">No active tasks</p>}
                  >
                    <For each={orderedTaskGroups()}>
                      {group => {
                        const item = createMemo(() =>
                          accordion().items.find(candidate => candidate.taskId === group.taskId),
                        );
                        const pendingFeedback = createMemo(() =>
                          pendingFeedbackForTask(group.taskId).filter(
                            request => request.status === 'pending',
                          ),
                        );
                        return (
                          <div
                            role="button"
                            tabIndex={0}
                            class="ah-task-row"
                            classList={{
                              'is-selected': selectedTask()?.taskId === group.taskId,
                              'has-feedback': pendingFeedback().length > 0,
                            }}
                            data-testid="active-task-row"
                            data-task-id={group.taskId}
                            data-branch-path={branchPathForGroup(group) ?? ''}
                            data-branch-id={branchIdForGroup(group) ?? ''}
                            data-task-status={item()?.status ?? 'queued'}
                            data-feedback-state={pendingFeedback().length > 0 ? 'pending' : 'none'}
                            data-feedback-count={pendingFeedback().length}
                            data-task-status-history={statusHistoryForGroup(
                              group,
                              eventsBySession(),
                            )}
                            onClick={() => void focusOrOpenTaskBranch(group)}
                            onKeyDown={event => {
                              if (event.key === 'Enter' || event.key === ' ') {
                                event.preventDefault();
                                void focusOrOpenTaskBranch(group);
                              }
                            }}
                          >
                            <div class="ah-task-row-main">
                              <span class="ah-task-title">{group.title}</span>
                              <span class="ah-task-meta">
                                <TaskStatusLabel
                                  taskId={group.taskId}
                                  status={taskStatusFor(group, item()?.status ?? 'queued')}
                                  busy={resumingTaskId() === group.taskId}
                                  onResume={taskId => void resumeTask(taskId)}
                                />
                                <span>{group.sessions.length} agents</span>
                                <Show when={pendingFeedback().length > 0}>
                                  <span data-testid="active-task-feedback-badge">feedback</span>
                                </Show>
                              </span>
                            </div>
                            <div class="ah-task-actions">
                              <button
                                class="ah-task-open-window"
                                type="button"
                                data-testid="active-task-open-window"
                                title="Open in new window"
                                onClick={event => {
                                  event.stopPropagation();
                                  void focusOrOpenTaskBranch(group, true);
                                }}
                              >
                                Open in new window
                              </button>
                              <button
                                class="ah-task-share"
                                type="button"
                                data-testid="active-task-share"
                                title="Share Task"
                                aria-label={`Share Task ${group.title}`}
                                disabled={lastShareStatus() === 'creating'}
                                onClick={event => {
                                  event.stopPropagation();
                                  void shareTask(group);
                                }}
                              >
                                Share
                              </button>
                            </div>
                          </div>
                        );
                      }}
                    </For>
                  </Show>
                </div>
              </Show>
            </section>

            <section
              class="ah-focused"
              data-testid="focused-task-header"
              data-task-id={selectedTask()?.taskId ?? ''}
            >
              <div>
                <p class="ah-eyebrow">Focused Task</p>
                <h2 data-testid="focused-task-title">
                  {selectedTask()?.title ?? 'No task selected'}
                </h2>
                <p class="ah-focused-meta">
                  <span data-testid="focused-task-agent-count">
                    {selectedTask()?.sessions.length ?? 0}
                  </span>
                  {' agents · '}
                  <span data-testid="selected-session-id">{selectedSessionId() ?? 'none'}</span>
                  <Show when={(selectedTask()?.sessions.length ?? 0) > 1}>
                    <span class="ah-stream-picker" data-testid="stream-picker">
                      <For each={selectedTask()?.sessions ?? []}>
                        {session => (
                          <button
                            type="button"
                            data-testid="stream-picker-option"
                            data-session-id={session.id}
                            aria-pressed={selectedStreamSessionId() === session.id}
                            onClick={() => selectStream(session.id)}
                          >
                            {session.agentType}
                          </button>
                        )}
                      </For>
                    </span>
                  </Show>
                  <Show when={channelRoutingIndicator()}>
                    {indicator => (
                      <span data-testid="channel-routing-indicator">{indicator()}</span>
                    )}
                  </Show>
                </p>
              </div>
              <span
                class="ah-status-pill"
                data-testid="focused-task-status"
                data-task-status={selectedAccordionItem()?.status ?? 'queued'}
              >
                <Show when={selectedTask()} fallback={selectedAccordionItem()?.status ?? 'queued'}>
                  {task => (
                    <TaskStatusLabel
                      taskId={task().taskId}
                      status={taskStatusFor(task(), selectedAccordionItem()?.status ?? 'queued')}
                      busy={resumingTaskId() === task().taskId}
                      onResume={taskId => void resumeTask(taskId)}
                    />
                  )}
                </Show>
              </span>
            </section>

            <section class="ah-files" data-testid="modified-file-list">
              <div class="ah-section-title">
                <span>Modified Files</span>
                <span data-testid="modified-file-count">{modifiedFilesVm().fileCount}</span>
              </div>
              <Show
                when={modifiedFilesVm().hasFiles}
                fallback={<p class="ah-empty">No file changes yet</p>}
              >
                <For each={modifiedFilesVm().filteredFiles}>
                  {file => (
                    <div
                      class="ah-file-row"
                      data-testid="modified-file-row"
                      data-file-path={file.path}
                      data-file-status={file.status}
                    >
                      <span>{file.path}</span>
                      <span>
                        +{file.linesAdded} -{file.linesRemoved}
                      </span>
                    </div>
                  )}
                </For>
              </Show>
            </section>

            <section class="ah-timeline-shell">
              <div class="ah-section-title">
                <span>Activity Timeline</span>
                <span data-testid="timeline-card-count">{timelineCards().length}</span>
              </div>
              <div class="ah-event-stats">
                <span data-testid="timeline-event-count">{selectedTaskEventCount()}</span>
                <span data-testid="sse-event-count">{sseEventCount()}</span>
              </div>
              <div
                class="ah-timeline"
                data-testid="activity-timeline"
                ref={element => {
                  timelineElement = element;
                }}
                onScroll={() => persistState({ timelineScrollTop: timelineElement?.scrollTop })}
              >
                <Show
                  when={timelineCards().length > 0}
                  fallback={<p class="ah-empty">Waiting for activity</p>}
                >
                  <For each={timelineCards()}>
                    {card => (
                      <article
                        class="ah-card"
                        data-testid="activity-card"
                        data-card-id={card.id}
                        data-card-type={card.type}
                        data-session-id={card.sessionId}
                        data-agentharborfs-uri={card.previewUri ?? ''}
                        role={card.previewUri !== undefined ? 'button' : undefined}
                        tabIndex={card.previewUri !== undefined ? 0 : undefined}
                        onClick={() => void openAgentHarborFsPreview(card)}
                        onKeyDown={event => {
                          if (event.key === 'Enter' || event.key === ' ') {
                            event.preventDefault();
                            void openAgentHarborFsPreview(card);
                          }
                        }}
                      >
                        <header>
                          <span>{card.type}</span>
                          <time dateTime={card.timestamp.toISOString()}>
                            {card.timestamp.toLocaleTimeString()}
                          </time>
                        </header>
                        <p>{card.text}</p>
                      </article>
                    )}
                  </For>
                </Show>
              </div>
            </section>

            <section
              class="ah-reply"
              data-testid="reply-input-panel"
              data-reply-state={replyInputVm().state}
              data-feedback-id={replyInputVm().banner?.feedbackId ?? ''}
            >
              <Show when={replyInputVm().banner}>
                {banner => <FeedbackBanner banner={banner()} />}
              </Show>

              <Show when={replyError() !== undefined}>
                <p class="ah-reply-error" data-testid="reply-error">
                  {replyError()}
                </p>
              </Show>

              <div class="ah-reply-actions">
                <For each={replyInputVm().quickActions}>
                  {action => (
                    <button
                      type="button"
                      data-testid={`reply-quick-${action.id}`}
                      disabled={!replyInputVm().enabled}
                      onClick={() => void submitFeedbackResponse(action.response)}
                    >
                      {action.label}
                    </button>
                  )}
                </For>
                <button
                  type="button"
                  data-testid="reply-mode-toggle"
                  aria-pressed={replyMode() === 'multi-line'}
                  onClick={() =>
                    setReplyMode(current =>
                      current === 'single-line' ? 'multi-line' : 'single-line',
                    )
                  }
                >
                  {replyMode() === 'single-line' ? 'Multi' : 'Single'}
                </button>
                <button
                  type="button"
                  data-testid="reply-voice"
                  data-voice-mode={voiceMode()}
                  data-always-on-stream-id={alwaysOnStreamId() ?? ''}
                  disabled={!replyInputVm().enabled || isRecordingVoice() || isSubmittingReply()}
                  onClick={() => void submitVoiceFeedbackResponse()}
                >
                  {isRecordingVoice()
                    ? voiceMode() === 'always-on'
                      ? 'Streaming'
                      : voiceMode() === 'hold-to-talk'
                        ? 'Holding'
                        : 'Listening'
                    : voiceMode() === 'always-on'
                      ? 'Always'
                      : voiceMode() === 'hold-to-talk'
                        ? 'Hold'
                        : 'Voice'}
                </button>
              </div>

              <div class="ah-reply-row">
                <textarea
                  data-testid="reply-input"
                  rows={replyMode() === 'multi-line' ? 4 : 1}
                  value={replyDraft()}
                  disabled={!replyInputVm().enabled}
                  placeholder={replyInputVm().snapshot.placeholder}
                  onInput={event => setReplyDraft(event.currentTarget.value)}
                  onKeyDown={event => {
                    if (
                      event.key === 'Enter' &&
                      (event.metaKey || event.ctrlKey || replyMode() === 'single-line') &&
                      !event.shiftKey
                    ) {
                      event.preventDefault();
                      submitTypedFeedbackResponse();
                    }
                  }}
                />
                <button
                  type="button"
                  data-testid="reply-submit"
                  disabled={!replyInputVm().canSubmit}
                  onClick={submitTypedFeedbackResponse}
                >
                  {replyInputVm().snapshot.submitLabel}
                </button>
              </div>
            </section>
          </>
        }
      >
        <section class="ah-task-entry" data-testid="new-task-panel">
          <div class="ah-task-entry-header">
            <button
              class="ah-back-button"
              data-testid="new-task-back"
              type="button"
              onClick={closeTaskEntry}
            >
              Back
            </button>
            <div>
              <h2>New Task</h2>
              <p>Workspace task entry</p>
            </div>
          </div>

          <label class="ah-field">
            <span>Prompt</span>
            <textarea
              data-testid="new-task-prompt"
              value={newTaskForm().prompt}
              rows="5"
              placeholder="Describe the task"
              onInput={event => updateTaskEntryField('prompt', event.currentTarget.value)}
              onKeyDown={event => {
                if (event.key === 'Enter' && (event.metaKey || event.ctrlKey)) {
                  event.preventDefault();
                  void submitNewTask();
                }
              }}
            />
          </label>

          <label class="ah-field">
            <span>Workspace</span>
            <input
              data-testid="new-task-workspace"
              value={newTaskForm().workspacePath}
              onInput={event => updateTaskEntryField('workspacePath', event.currentTarget.value)}
            />
          </label>

          <label class="ah-field">
            <span>Branch</span>
            <input
              data-testid="new-task-branch"
              value={newTaskForm().branch}
              onInput={event => updateTaskEntryField('branch', event.currentTarget.value)}
            />
          </label>

          <div class="ah-task-entry-grid">
            <label class="ah-field">
              <span>Agent</span>
              <input
                data-testid="new-task-agent"
                value={newTaskForm().agentType}
                onInput={event => updateTaskEntryField('agentType', event.currentTarget.value)}
              />
            </label>

            <label class="ah-field">
              <span>Model</span>
              <input
                data-testid="new-task-model"
                value={newTaskForm().model}
                onInput={event => updateTaskEntryField('model', event.currentTarget.value)}
              />
            </label>
          </div>

          <Show
            when={
              workspaceDefaultsError() !== undefined &&
              newTaskForm().workspacePath.trim().length === 0
            }
          >
            <p class="ah-form-error" data-testid="new-task-workspace-error">
              {workspaceDefaultsError()}
            </p>
          </Show>

          <Show when={taskEntryError() !== undefined}>
            <p class="ah-form-error" data-testid="new-task-error">
              {taskEntryError()}
            </p>
          </Show>

          <div class="ah-form-errors" data-testid="new-task-validation">
            <For each={taskEntryVm().validationErrors}>
              {validationError => <span>{validationError}</span>}
            </For>
          </div>

          <div class="ah-task-entry-actions">
            <button
              data-testid="new-task-submit"
              type="button"
              disabled={!taskEntryVm().canSubmit}
              onClick={() => void submitNewTask()}
            >
              {taskEntryVm().submitButtonText}
            </button>
          </div>
        </section>
      </Show>
    </main>
  );
}

export const __test__ = {
  buildTaskGroups,
  channelRoutingIndicatorFromEvents,
  latestStatusFromEvents,
  modifiedFilesFromEvents,
  selectedSessionFor,
  toTimelineCard,
};

const root = typeof document === 'undefined' ? null : document.getElementById('root');
if (root) {
  render(() => <App />, root);
}
