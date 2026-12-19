/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { spawn, spawnSync, type ChildProcessByStdio } from 'node:child_process';
import fsSync from 'node:fs';
import fs from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import type { Readable } from 'node:stream';
import { TextDecoder } from 'node:util';

import { browser } from '@wdio/globals';

const extensionRoot = path.resolve(__dirname, '..', '..', '..');
const repoRoot = path.resolve(extensionRoot, '..', '..');
const scenarioPath = path.join(
  repoRoot,
  'tests',
  'ide-e2e',
  'scenarios',
  'single-task-impl-then-review.yaml',
);
const scenarioDirectory = path.dirname(scenarioPath);
const portAnnouncementPrefix = '[llm-api-proxy] Server listening on port ';
const daemonByteStringKeys = new Set([
  'description',
  'file_path',
  'innerEvent',
  'message',
  'mount_path',
  'old_string',
  'parentSessionId',
  'path',
  'provider',
  'subAgentId',
  'tool_args',
  'tool_execution_id',
  'tool_name',
  'tool_output',
  'working_copy_mode',
]);

type LlmMockChild = ChildProcessByStdio<null, Readable, Readable>;

export const singleTaskScenario = {
  taskAssertionId: 'ide-task-single-001',
  title: 'Implement greeting helper',
  prompt: 'Editor M2 manager kickoff: single task implementation then review',
  expectedFile: 'src/lib.rs',
  expectedSnippets: ['src/lib.rs', 'Review approved', 'Supervisor marked ide-task-single-001'],
};

export interface ScenarioDefinition {
  scenarioFile: string;
  taskAssertionId: string;
  title: string;
  prompt: string;
  branchId?: string;
  workspacePath?: string;
}

export const feedbackImmediateScenario: ScenarioDefinition & {
  feedbackId: string;
  responseText: string;
  expectedFile: string;
} = {
  scenarioFile: 'feedback-request-immediate-response.yaml',
  taskAssertionId: 'ide-task-feedback-immediate',
  title: 'Immediate feedback approval',
  prompt: 'Editor M2 manager kickoff: immediate feedback request',
  feedbackId: 'feedback-immediate-001',
  responseText: 'Approved from editor reply overlay',
  expectedFile: '.ah/feedback/immediate-response.txt',
};

export const feedbackDelayedScenario: ScenarioDefinition & {
  feedbackId: string;
  responseText: string;
  expectedFile: string;
} = {
  scenarioFile: 'feedback-request-delayed-response.yaml',
  taskAssertionId: 'ide-task-feedback-delayed',
  title: 'Delayed feedback approval',
  prompt: 'Editor M2 manager kickoff: delayed feedback request',
  feedbackId: 'feedback-delayed-001',
  responseText: 'Approved after checking the diff',
  expectedFile: '.ah/feedback/delayed-response.txt',
};

export function scenarioFilePath(scenarioFile: string): string {
  return path.join(scenarioDirectory, scenarioFile);
}

export interface CreateTaskResponse {
  task_id: string;
  session_ids: string[];
  status: string;
}

export interface TaskSessionInfo {
  id: string;
  status: string;
  prompt?: string;
  role?: string;
  started_at?: string;
  ended_at?: string;
}

export interface TaskSessionsResponse {
  task_id: string;
  sessions: TaskSessionInfo[];
  total: number;
}

export interface SessionHistoryResponse {
  events: unknown[];
  has_more: boolean;
  oldest_timestamp: number;
  total_count: number;
}

export interface FeedbackResponseItem {
  id: string;
  taskId: string;
  sessionId?: string;
  type: string;
  question: string;
  status: string;
  response?: unknown;
  comment?: string;
  createdAt: string;
  updatedAt: string;
}

export interface FeedbackListResponse {
  taskId: string;
  items: FeedbackResponseItem[];
  total: number;
}

export interface FeedbackGateConfig {
  taskId: string;
  feedbackId: string;
  expectedText: string;
  timeoutMs?: number;
}

export interface CreateFeedbackRequest {
  type?: string;
  question: string;
  /** Required: the server refuses a feedback request that names no session. */
  sessionId: string;
}

export interface SessionsListResponse {
  items: unknown[];
}

export interface SnapshotMetadata {
  id: string;
  contentId: string;
  workspacePath: string;
  sessionId?: string;
  branchId?: string;
}

export interface AgentHarborFsBranchInfo {
  id: string;
  name?: string;
  workspacePath: string;
  sessionId?: string;
  baseSnapshot: { id: string; contentId: string };
  headSnapshot: { id: string; contentId: string };
  createdAt: string;
  updatedAt: string;
}

interface SidebarSessionInfo {
  id: string;
  status: string;
  parentSessionIds: string[];
  labels: Record<string, string>;
}

export interface PostedScenarioTask {
  taskId: string;
  response: CreateTaskResponse;
  workspacePath: string;
  llmMock: LlmMockServer;
  scenarioPath: string;
}

export interface MockAgentLaunchSettings {
  agentType: 'acp';
  model: string;
  acpCommandBinary: string;
  acpCommandArgs: string[];
  llmProviderBaseUrl: string;
  llmProviderApiStyle: 'anthropic';
  llmProviderApiKey: string;
}

export interface GitWorkspace {
  root: string;
  branch: string;
}

export class LlmMockServer {
  private constructor(
    private readonly child: LlmMockChild,
    readonly baseUrl: string,
    readonly requestLogPath: string,
  ) {}

  static async start(
    evidenceName: string,
    selectedScenarioPath = scenarioPath,
  ): Promise<LlmMockServer> {
    const binary = resolveWorkspaceBinary('llm-api-proxy', 'llm-api-proxy', 'LLM_API_PROXY_BIN');
    const evidenceDir = evidenceDirectory(evidenceName);
    await fs.mkdir(evidenceDir, { recursive: true });

    const requestLogPath = path.join(evidenceDir, 'llm-mock-requests.jsonl');
    const stdoutLog = fsSync.createWriteStream(path.join(evidenceDir, 'llm-mock.stdout.log'));
    const stderrLog = fsSync.createWriteStream(path.join(evidenceDir, 'llm-mock.stderr.log'));
    const child = spawn(
      binary,
      [
        'test-server',
        '--port',
        '0',
        '--scenario-file',
        selectedScenarioPath,
        '--agent-type',
        'mock-agent',
        '--backend-style',
        'anthropic',
        '--request-log',
        requestLogPath,
        '--log-body',
        '--log-responses',
        '--minimize-logs',
      ],
      { cwd: repoRoot, env: process.env, stdio: ['ignore', 'pipe', 'pipe'] },
    );

    child.stdout.pipe(stdoutLog);
    child.stderr.pipe(stderrLog);
    const port = await waitForPort(child);
    return new LlmMockServer(child, `http://127.0.0.1:${port}`, requestLogPath);
  }

  async stop(): Promise<void> {
    if (this.child.killed || this.child.exitCode !== null) {
      return;
    }
    this.child.kill('SIGTERM');
    const exited = await new Promise<boolean>(resolve => {
      const timeout = setTimeout(() => resolve(false), 5000);
      this.child.once('exit', () => {
        clearTimeout(timeout);
        resolve(true);
      });
    });
    if (!exited && this.child.exitCode === null) {
      this.child.kill('SIGKILL');
    }
  }
}

export function daemonBaseUrl(): string {
  const baseUrl = process.env['AH_VSCODE_E2E_BASE_URL'];
  if (!baseUrl) {
    throw new Error('AH_VSCODE_E2E_BASE_URL was not configured by the WDIO harness');
  }
  return baseUrl;
}

export async function postSingleTaskScenario(
  evidenceName: string,
  overrides: { taskAssertionId?: string; title?: string; workspacePath?: string } = {},
): Promise<PostedScenarioTask> {
  return postEditorScenario(evidenceName, {
    scenarioFile: path.basename(scenarioPath),
    taskAssertionId: overrides.taskAssertionId ?? singleTaskScenario.taskAssertionId,
    title: overrides.title ?? singleTaskScenario.title,
    prompt: singleTaskScenario.prompt,
    ...(overrides.workspacePath !== undefined ? { workspacePath: overrides.workspacePath } : {}),
  });
}

export async function postEditorScenario(
  evidenceName: string,
  definition: ScenarioDefinition,
): Promise<PostedScenarioTask> {
  const selectedScenarioPath = path.join(scenarioDirectory, definition.scenarioFile);
  await fs.access(selectedScenarioPath);
  const llmMock = await LlmMockServer.start(evidenceName, selectedScenarioPath);
  const workspacePath =
    definition.workspacePath !== undefined
      ? await prepareWorkspaceAt(definition.workspacePath)
      : await prepareWorkspace(evidenceName);
  const evidenceDir = evidenceDirectory(evidenceName);
  await fs.mkdir(evidenceDir, { recursive: true });

  const mockAgentBinary = resolveWorkspaceBinary(
    'mock-agent',
    'mock-agent',
    'AH_MOCK_AGENT_BINARY',
  );
  const response = await fetchJson<CreateTaskResponse>('/api/v1/tasks', {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify({
      prompt: definition.prompt,
      repo: { mode: 'none' },
      runtime: { type: 'local' },
      output: { format: 'stream-json', flavor: 'ah', nonInteractive: true },
      workspace_path: workspacePath,
      working_copy_mode: 'in_place',
      agents: [
        {
          type: 'acp',
          acpStdioLaunchCommand: {
            binary: mockAgentBinary,
            args: [
              '--scenario',
              selectedScenarioPath,
              '--disable-follower',
              '--grace-period-ms',
              '0',
              '--log-file',
              path.join(evidenceDir, 'mock-agent.log'),
              '--log-level',
              'debug',
            ],
          },
        },
      ],
      llmProvider: {
        apiStyle: 'anthropic',
        baseUrl: llmMock.baseUrl,
        apiKey: 'test-key-manager_agent',
        model: 'test-model',
      },
      taskExecutor: { engine: 'agent-harbor' },
      labels: {
        agentHarborTaskId: definition.taskAssertionId,
        agentHarborTaskTitle: definition.title,
        'agentHarbor.taskId': definition.taskAssertionId,
        'agentHarbor.taskTitle': definition.title,
        ...(definition.branchId !== undefined
          ? {
              agentHarborBranchId: definition.branchId,
              'agentHarbor.branchId': definition.branchId,
            }
          : {}),
      },
    }),
  });

  return {
    taskId: response.task_id,
    response,
    workspacePath,
    llmMock,
    scenarioPath: selectedScenarioPath,
  };
}

export async function mockAgentLaunchSettings(
  evidenceName: string,
  llmMock: LlmMockServer,
  selectedScenarioPath = scenarioPath,
): Promise<MockAgentLaunchSettings> {
  const evidenceDir = evidenceDirectory(evidenceName);
  await fs.mkdir(evidenceDir, { recursive: true });
  return {
    agentType: 'acp',
    model: 'test-model',
    acpCommandBinary: resolveWorkspaceBinary('mock-agent', 'mock-agent', 'AH_MOCK_AGENT_BINARY'),
    acpCommandArgs: [
      '--scenario',
      selectedScenarioPath,
      '--disable-follower',
      '--grace-period-ms',
      '0',
      '--log-file',
      path.join(evidenceDir, 'mock-agent.log'),
      '--log-level',
      'debug',
    ],
    llmProviderBaseUrl: llmMock.baseUrl,
    llmProviderApiStyle: 'anthropic',
    llmProviderApiKey: 'test-key-manager_agent',
  };
}

export async function prepareGitWorkspace(
  name: string,
  branch = 'editor-support-m7',
): Promise<GitWorkspace> {
  const root = await fs.mkdtemp(path.join(os.tmpdir(), `ah-vscode-${name}-`));
  await fs.mkdir(path.join(root, 'src'), { recursive: true });
  await fs.writeFile(
    path.join(root, 'Cargo.toml'),
    `[package]
name = "editor-feedback-fixture"
version = "0.1.0"
edition = "2021"
`,
  );
  await fs.writeFile(
    path.join(root, 'src', 'lib.rs'),
    `pub fn greet(name: &str) -> String {
    todo!("implement greeting")
}
`,
  );
  runGit(root, ['init']);
  runGit(root, ['config', 'user.email', 'editor-m7@example.test']);
  runGit(root, ['config', 'user.name', 'Editor M7']);
  runGit(root, ['add', '.']);
  runGit(root, ['commit', '-m', 'Initial fixture']);
  runGit(root, ['checkout', '-b', branch]);
  return { root, branch };
}

const feedbackGateScript = `import fs from 'node:fs/promises';

const configPath = process.argv[2];
if (!configPath) {
  throw new Error('usage: node wait-for-feedback-answer.mjs <config.json>');
}

const sleep = ms => new Promise(resolve => setTimeout(resolve, ms));
const startedAt = Date.now();
let config;

while (Date.now() - startedAt < 9_000) {
  try {
    config = JSON.parse(await fs.readFile(configPath, 'utf8'));
    break;
  } catch (error) {
    if (error && error.code !== 'ENOENT') {
      throw error;
    }
    await sleep(100);
  }
}

if (!config) {
  throw new Error(\`m7-feedback-gate timed out waiting for config \${configPath}\`);
}

const timeoutMs = Number(config.timeoutMs ?? 9_000);
const baseUrl = String(config.daemonBaseUrl).replace(/\\/$/, '');
const taskId = String(config.taskId);
const feedbackId = String(config.feedbackId);
const expectedText = String(config.expectedText ?? '');
const url = \`\${baseUrl}/api/v1/tasks/\${encodeURIComponent(taskId)}/feedback/\${encodeURIComponent(feedbackId)}\`;

while (Date.now() - startedAt < timeoutMs) {
  const response = await fetch(url);
  if (!response.ok) {
    throw new Error(\`m7-feedback-gate GET \${url} failed with HTTP \${response.status}: \${await response.text()}\`);
  }
  const item = await response.json();
  const itemJson = JSON.stringify(item);
  if (item.status === 'answered') {
    if (expectedText && !itemJson.includes(expectedText)) {
      throw new Error(\`m7-feedback-gate saw answered feedback without expected text \${JSON.stringify(expectedText)}: \${itemJson}\`);
    }
    console.log(\`m7-feedback-gate answered \${feedbackId}: \${itemJson}\`);
    process.exit(0);
  }
  await sleep(150);
}

throw new Error(\`m7-feedback-gate timed out before feedback \${feedbackId} was answered\`);
`;

export async function installFeedbackGateScript(workspaceRoot: string): Promise<string> {
  const feedbackDir = path.join(workspaceRoot, '.ah', 'feedback');
  await fs.mkdir(feedbackDir, { recursive: true });
  const scriptPath = path.join(feedbackDir, 'wait-for-feedback-answer.mjs');
  await fs.writeFile(scriptPath, feedbackGateScript, { mode: 0o755 });
  return scriptPath;
}

export async function writeFeedbackGateConfig(
  workspaceRoot: string,
  gateName: string,
  config: FeedbackGateConfig,
): Promise<string> {
  const feedbackDir = path.join(workspaceRoot, '.ah', 'feedback');
  await fs.mkdir(feedbackDir, { recursive: true });
  const configPath = path.join(feedbackDir, `${gateName}.json`);
  const tempPath = `${configPath}.${process.pid}.tmp`;
  await fs.writeFile(
    tempPath,
    `${JSON.stringify({ daemonBaseUrl: daemonBaseUrl(), ...config }, null, 2)}\n`,
  );
  await fs.rename(tempPath, configPath);
  return configPath;
}

export async function openWorkspaceFolder(workspacePath: string): Promise<void> {
  await browser.executeWorkbench(async (vscode, folderPath) => {
    type WorkspaceFolderLike = { uri: { fsPath: string } };
    const hasFolder = () =>
      vscode.workspace.workspaceFolders?.some(
        (folder: WorkspaceFolderLike) => folder.uri.fsPath === folderPath,
      ) ?? false;

    const count = vscode.workspace.workspaceFolders?.length ?? 0;
    const updated = vscode.workspace.updateWorkspaceFolders(0, count, {
      uri: vscode.Uri.file(folderPath),
      name: 'Editor M7 workspace',
    });
    if (!updated) {
      throw new Error(`failed to open workspace folder: ${folderPath}`);
    }
    if (hasFolder()) {
      return;
    }

    await new Promise<void>((resolve, reject) => {
      const subscriptionRef: { current?: { dispose(): void } } = {};
      const timeout = setTimeout(() => {
        subscriptionRef.current?.dispose();
        const visibleFolders = (vscode.workspace.workspaceFolders ?? [])
          .map((folder: WorkspaceFolderLike) => folder.uri.fsPath)
          .join(', ');
        reject(
          new Error(
            `workspace folder ${folderPath} was not visible after update; visible=[${visibleFolders}]`,
          ),
        );
      }, 5000);
      subscriptionRef.current = vscode.workspace.onDidChangeWorkspaceFolders(() => {
        if (!hasFolder()) {
          return;
        }
        clearTimeout(timeout);
        subscriptionRef.current?.dispose();
        resolve();
      });
    });
  }, workspacePath);
}

export async function configureNewTaskDefaults(
  daemonUrl: string,
  launch: MockAgentLaunchSettings,
): Promise<void> {
  await browser.executeWorkbench(
    async (vscode, settings) => {
      const target = vscode.ConfigurationTarget.Global;
      const config = vscode.workspace.getConfiguration('agentHarbor');
      await config.update('daemonUrl', settings.daemonUrl, target);
      await config.update('newTask.agentType', settings.agentType, target);
      await config.update('newTask.agentVersion', 'latest', target);
      await config.update('newTask.model', settings.model, target);
      await config.update('newTask.workingCopyMode', 'in_place', target);
      await config.update('newTask.taskExecutorEngine', 'agent-harbor', target);
      await config.update('newTask.acpCommandBinary', settings.acpCommandBinary, target);
      await config.update('newTask.acpCommandArgs', settings.acpCommandArgs, target);
      await config.update('newTask.llmProviderBaseUrl', settings.llmProviderBaseUrl, target);
      await config.update('newTask.llmProviderApiStyle', settings.llmProviderApiStyle, target);
      await config.update('newTask.llmProviderApiKey', settings.llmProviderApiKey, target);
    },
    {
      daemonUrl,
      ...launch,
    },
  );
}

export async function getSessionDetails(sessionId: string): Promise<unknown> {
  return fetchJson<unknown>(`/api/v1/sessions/${encodeURIComponent(sessionId)}`);
}

export async function getTaskSessions(taskId: string): Promise<TaskSessionsResponse> {
  return fetchJson<TaskSessionsResponse>(`/api/v1/tasks/${encodeURIComponent(taskId)}/sessions`);
}

export async function listSessions(): Promise<SessionsListResponse> {
  return fetchJson<SessionsListResponse>('/api/v1/sessions?perPage=100');
}

export async function createSnapshot(request: {
  workspacePath?: string;
  sessionId?: string;
  branchId?: string;
  name?: string;
}): Promise<SnapshotMetadata> {
  return fetchJson<SnapshotMetadata>('/api/v1/snapshots', {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify(request),
  });
}

export async function createAgentHarborFsBranch(request: {
  fromSnapshot: string;
  name?: string;
  sessionId?: string;
}): Promise<AgentHarborFsBranchInfo> {
  return fetchJson<AgentHarborFsBranchInfo>('/api/v1/branches', {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify(request),
  });
}

export async function createFeedbackRequest(
  taskId: string,
  request: CreateFeedbackRequest,
): Promise<FeedbackResponseItem> {
  const created = await fetchJson<{ id: string }>(
    `/api/v1/tasks/${encodeURIComponent(taskId)}/feedback`,
    {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify(request),
    },
  );
  return fetchJson<FeedbackResponseItem>(
    `/api/v1/tasks/${encodeURIComponent(taskId)}/feedback/${encodeURIComponent(created.id)}`,
  );
}

export async function listFeedback(taskId: string): Promise<FeedbackListResponse> {
  return fetchJson<FeedbackListResponse>(`/api/v1/tasks/${encodeURIComponent(taskId)}/feedback`);
}

function normalizeDaemonEvent(event: unknown): unknown {
  return normalizeDaemonValue(event);
}

function normalizeDaemonValue(value: unknown, key?: string): unknown {
  if (Array.isArray(value)) {
    if (
      key !== undefined &&
      daemonByteStringKeys.has(key) &&
      value.every(item => Number.isInteger(item) && item >= 0 && item <= 255)
    ) {
      return parseDecodedDaemonValue(new TextDecoder().decode(Uint8Array.from(value)));
    }
    return value.map(item => normalizeDaemonValue(item));
  }

  if (value !== null && typeof value === 'object') {
    return Object.fromEntries(
      Object.entries(value as Record<string, unknown>).map(([entryKey, entryValue]) => [
        entryKey,
        normalizeDaemonValue(entryValue, entryKey),
      ]),
    );
  }

  return value;
}

function parseDecodedDaemonValue(value: string): unknown {
  const trimmed = value.trim();
  if (!trimmed || !['{', '[', '"'].includes(trimmed[0]!)) {
    return value;
  }

  try {
    return normalizeDaemonValue(JSON.parse(trimmed));
  } catch {
    return value;
  }
}

export async function getSessionHistory(sessionId: string): Promise<SessionHistoryResponse> {
  const history = await fetchJson<SessionHistoryResponse>(
    `/api/v1/sessions/${encodeURIComponent(sessionId)}/events/history?limit=200`,
  );
  return {
    ...history,
    events: history.events.map(normalizeDaemonEvent),
  };
}

export async function allTaskHistory(taskId: string): Promise<{
  sessions: TaskSessionInfo[];
  histories: Record<string, SessionHistoryResponse>;
  totalEvents: number;
}> {
  const sessions = await getTaskSessions(taskId);
  const histories: Record<string, SessionHistoryResponse> = {};
  let totalEvents = 0;
  for (const session of sessions.sessions) {
    const history = await getSessionHistory(session.id);
    histories[session.id] = history;
    totalEvents += history.total_count;
  }
  return { sessions: sessions.sessions, histories, totalEvents };
}

export async function allSidebarTaskHistory(taskAssertionId: string): Promise<{
  sessions: SidebarSessionInfo[];
  histories: Record<string, SessionHistoryResponse>;
  totalEvents: number;
}> {
  const sessions = await listSessions();
  const normalized = sessions.items.map(normalizeSidebarSession).filter(session => session.id);
  const byId = new Map(normalized.map(session => [session.id, session]));
  const taskSessions = normalized.filter(
    session => taskIdFromRoot(rootSidebarSessionFor(session, byId)) === taskAssertionId,
  );
  const histories: Record<string, SessionHistoryResponse> = {};
  let totalEvents = 0;
  for (const session of taskSessions) {
    const history = await getSessionHistory(session.id);
    histories[session.id] = history;
    totalEvents += history.total_count;
  }
  return { sessions: taskSessions, histories, totalEvents };
}

export async function waitForTaskActivity(
  taskId: string,
  timeoutMs = 15_000,
): Promise<Awaited<ReturnType<typeof allTaskHistory>>> {
  return waitFor(
    async () => {
      const state = await allTaskHistory(taskId);
      const hasEvents = state.totalEvents > 0;
      const hasTerminalSession =
        state.sessions.length > 0 && state.sessions.some(session => isTerminal(session.status));
      const hasTerminalHistory = Object.values(state.histories).some(history =>
        history.events.some(isTerminalStatusEvent),
      );
      return hasEvents && (hasTerminalSession || hasTerminalHistory) ? state : undefined;
    },
    timeoutMs,
    `task ${taskId} to produce history and reach a terminal state`,
  );
}

export async function waitForAdditionalTaskEvents(
  taskId: string,
  previousTotal: number,
  timeoutMs = 15_000,
): Promise<Awaited<ReturnType<typeof allTaskHistory>>> {
  return waitFor(
    async () => {
      const state = await allTaskHistory(taskId);
      return state.totalEvents > previousTotal ? state : undefined;
    },
    timeoutMs,
    `task ${taskId} to emit more than ${previousTotal} events`,
  );
}

export async function waitForAdditionalSidebarTaskEvents(
  taskAssertionId: string,
  previousTotal: number,
  timeoutMs = 15_000,
): Promise<Awaited<ReturnType<typeof allSidebarTaskHistory>>> {
  return waitFor(
    async () => {
      const state = await allSidebarTaskHistory(taskAssertionId);
      return state.totalEvents > previousTotal ? state : undefined;
    },
    timeoutMs,
    `sidebar task ${taskAssertionId} to emit more than ${previousTotal} events`,
  );
}

export async function waitFor<T>(
  probe: () => Promise<T | undefined>,
  timeoutMs: number,
  description: string,
): Promise<T> {
  const deadline = Date.now() + timeoutMs;
  let lastError: unknown;
  while (Date.now() < deadline) {
    try {
      const result = await probe();
      if (result !== undefined) {
        return result;
      }
    } catch (error) {
      lastError = error;
    }
    await new Promise(resolve => setTimeout(resolve, 200));
  }
  throw new Error(`Timed out waiting for ${description}: ${String(lastError ?? 'no match')}`);
}

async function fetchJson<T>(pathname: string, init?: RequestInit): Promise<T> {
  const response = await fetch(`${daemonBaseUrl()}${pathname}`, init);
  const text = await response.text();
  if (!response.ok) {
    throw new Error(
      `${init?.method ?? 'GET'} ${pathname} failed with HTTP ${response.status}: ${text}`,
    );
  }
  return JSON.parse(text) as T;
}

function normalizeSidebarSession(rawSession: unknown): SidebarSessionInfo {
  const raw = normalizeDaemonValue(rawSession);
  const record =
    raw !== null && typeof raw === 'object' && !Array.isArray(raw)
      ? (raw as Record<string, unknown>)
      : {};
  const labels = {
    ...stringLabels(record['labels']),
    ...stringLabels(asRecord(record['task'])['labels']),
  };
  return {
    id: typeof record['id'] === 'string' ? record['id'] : '',
    status: typeof record['status'] === 'string' ? record['status'] : 'queued',
    parentSessionIds: Array.isArray(record['parentSessionIds'])
      ? record['parentSessionIds'].filter((value): value is string => typeof value === 'string')
      : [],
    labels,
  };
}

function asRecord(value: unknown): Record<string, unknown> {
  return value !== null && typeof value === 'object' && !Array.isArray(value)
    ? (value as Record<string, unknown>)
    : {};
}

function stringLabels(value: unknown): Record<string, string> {
  const record = asRecord(value);
  return Object.fromEntries(
    Object.entries(record).filter(
      (entry): entry is [string, string] => typeof entry[1] === 'string',
    ),
  );
}

function rootSidebarSessionFor(
  session: SidebarSessionInfo,
  byId: Map<string, SidebarSessionInfo>,
): SidebarSessionInfo {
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

function taskIdFromRoot(root: SidebarSessionInfo): string {
  return (
    root.labels['agentHarbor.taskId'] ??
    root.labels['agentHarborTaskId'] ??
    root.labels['taskId'] ??
    root.labels['task_id'] ??
    root.id
  );
}

function evidenceDirectory(name: string): string {
  const artifactRoot =
    process.env['AH_VSCODE_E2E_ARTIFACT_DIR'] ?? path.join(extensionRoot, 'test-results', 'wdio');
  const safeName = name.replace(/[^a-zA-Z0-9._-]/g, '-');
  return path.join(artifactRoot, safeName);
}

async function prepareWorkspace(name: string): Promise<string> {
  const safeName = name.replace(/[^a-zA-Z0-9._-]/g, '-');
  const workspacePath = await fs.mkdtemp(path.join(os.tmpdir(), `ah-vscode-${safeName}-`));
  return prepareWorkspaceAt(workspacePath);
}

async function prepareWorkspaceAt(workspacePath: string): Promise<string> {
  await fs.mkdir(path.join(workspacePath, 'src'), { recursive: true });
  await fs.writeFile(
    path.join(workspacePath, 'Cargo.toml'),
    `[package]
name = "editor-single-task-fixture"
version = "0.1.0"
edition = "2021"
`,
  );
  await fs.writeFile(
    path.join(workspacePath, 'src', 'lib.rs'),
    `pub fn greet(name: &str) -> String {
    todo!("implement greeting")
}
`,
  );
  return workspacePath;
}

function runGit(cwd: string, args: string[]): void {
  const result = spawnSync('git', args, { cwd, encoding: 'utf8' });
  if (result.status !== 0) {
    throw new Error(
      `git ${args.join(' ')} failed in ${cwd}\nstdout:\n${result.stdout}\nstderr:\n${result.stderr}`,
    );
  }
}

function resolveWorkspaceBinary(binaryName: string, packageName: string, envName: string): string {
  const configured = process.env[envName];
  if (configured) {
    fsSync.accessSync(configured, fsSync.constants.X_OK);
    return configured;
  }

  const exe = process.platform === 'win32' ? `${binaryName}.exe` : binaryName;
  const candidate = path.join(repoRoot, 'target', 'debug', exe);
  if (!fsSync.existsSync(candidate)) {
    const result = spawnSync('cargo', ['build', '-p', packageName, '--bin', binaryName], {
      cwd: repoRoot,
      env: process.env,
      stdio: 'inherit',
    });
    if (result.status !== 0) {
      throw new Error(`cargo build -p ${packageName} --bin ${binaryName} failed`);
    }
  }
  fsSync.accessSync(candidate, fsSync.constants.X_OK);
  return candidate;
}

function waitForPort(child: LlmMockChild): Promise<number> {
  return new Promise((resolve, reject) => {
    let buffer = '';
    const timeout = setTimeout(() => {
      cleanup();
      reject(new Error('llm-api-proxy did not announce a port within 10s'));
    }, 10_000);

    const onData = (chunk: Buffer) => {
      buffer += chunk.toString();
      const index = buffer.indexOf(portAnnouncementPrefix);
      if (index < 0) {
        return;
      }
      const after = buffer.slice(index + portAnnouncementPrefix.length);
      const match = /^(\d+)/.exec(after);
      if (!match) {
        return;
      }
      cleanup();
      resolve(Number(match[1]));
    };
    const onExit = (code: number | null, signal: NodeJS.Signals | null) => {
      cleanup();
      reject(
        new Error(`llm-api-proxy exited before announcing a port: code=${code} signal=${signal}`),
      );
    };
    const cleanup = () => {
      clearTimeout(timeout);
      child.stdout.off('data', onData);
      child.off('exit', onExit);
    };

    child.stdout.on('data', onData);
    child.once('exit', onExit);
  });
}

function isTerminal(status: string): boolean {
  // Both resource-axis states are terminal; a waiter that does not know them
  // times out instead of leaving. Mirrors `SessionStatus::is_terminal`.
  return [
    'completed',
    'failed',
    'cancelled',
    'stopped',
    'interrupted',
    'finished',
    'reclaimed',
  ].includes(status.toLowerCase());
}

function isTerminalStatusEvent(event: unknown): boolean {
  if (event === null || typeof event !== 'object' || Array.isArray(event)) {
    return false;
  }
  const record = event as Record<string, unknown>;
  return record['type'] === 'status' && typeof record['status'] === 'string'
    ? isTerminal(record['status'])
    : false;
}
