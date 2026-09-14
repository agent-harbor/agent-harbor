/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import crypto from 'node:crypto';
import fs from 'node:fs/promises';
import path from 'node:path';

import { browser, expect } from '@wdio/globals';

import { writeEvidence } from '../../helpers/artifacts';
import {
  allSidebarTaskHistory,
  daemonBaseUrl,
  postSingleTaskScenario,
  singleTaskScenario,
  waitFor,
  waitForTaskActivity,
  type PostedScenarioTask,
} from '../../helpers/scenario';
import { waitForStatusBarText } from '../../helpers/workbench';

interface ChatSessionsState {
  surface: 'webview' | 'chat-sessions' | 'both';
  available: boolean;
  registered: boolean;
  itemCount: number;
  lastError?: string;
  items: ChatSessionItemSnapshot[];
}

interface ChatSessionItemSnapshot {
  taskId: string;
  label: string;
  status?: string;
  resource: string;
  sessionIds: string[];
  changedFiles: ChangedFileSnapshot[];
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

interface ChatContentSnapshot {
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

interface ListSessionFilesResponse {
  items: Array<{
    path: string;
    status: string;
    linesAdded: number;
    linesRemoved: number;
    sessionId: string;
  }>;
}

const BASE_CONTENT = 'pub fn greet(name: &str) -> String {\n    todo!()\n}\n';
const HEAD_CONTENT = 'pub fn greet(name: &str) -> String {\n    format!("Hello, {name}")\n}\n';

async function chatSessionsState(): Promise<ChatSessionsState> {
  return browser.executeWorkbench(async vscode => {
    return (await vscode.commands.executeCommand(
      'agentHarbor.test.chatSessions.state',
    )) as ChatSessionsState;
  });
}

async function chatSessionContent(resource: string): Promise<ChatContentSnapshot> {
  return browser.executeWorkbench(async (vscode, target) => {
    return (await vscode.commands.executeCommand(
      'agentHarbor.test.chatSessions.content',
      target,
    )) as ChatContentSnapshot;
  }, resource);
}

async function waitForChatItem(
  taskAssertionId: string,
  predicate?: (item: ChatSessionItemSnapshot) => boolean,
  timeoutMs = 20_000,
): Promise<{
  state: ChatSessionsState;
  item: ChatSessionItemSnapshot;
}> {
  return waitFor(
    async () => {
      const state = await chatSessionsState();
      if (!state.available || !state.registered) {
        throw new Error(state.lastError ?? 'chatSessionsProvider API is not registered');
      }
      const item = state.items.find(candidate => candidate.taskId === taskAssertionId);
      if (item !== undefined && predicate !== undefined && !predicate(item)) {
        return undefined;
      }
      return item ? { state, item } : undefined;
    },
    timeoutMs,
    `Agent HQ chat session item ${taskAssertionId}`,
  );
}

async function listSessionFiles(sessionId: string): Promise<ListSessionFilesResponse> {
  const response = await fetch(
    `${daemonBaseUrl()}/api/v1/sessions/${encodeURIComponent(sessionId)}/files?perPage=100`,
  );
  const text = await response.text();
  if (!response.ok) {
    throw new Error(`listSessionFiles failed with HTTP ${response.status}: ${text}`);
  }
  return JSON.parse(text) as ListSessionFilesResponse;
}

async function postJson<T>(pathname: string, body: unknown): Promise<T> {
  const response = await fetch(`${daemonBaseUrl()}/api/v1${pathname}`, {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify(body),
  });
  const text = await response.text();
  if (!response.ok) {
    throw new Error(`POST ${pathname} failed with HTTP ${response.status}: ${text}`);
  }
  return JSON.parse(text) as T;
}

async function createSnapshot(
  workspacePath: string,
  sessionId: string,
  branchId: string | undefined,
  name: string,
): Promise<{ id: string; contentId: string }> {
  return postJson<{ id: string; contentId: string }>('/snapshots', {
    workspacePath,
    sessionId,
    branchId,
    name,
  });
}

async function createBranch(baseSnapshotId: string, sessionId: string): Promise<{ id: string }> {
  return postJson<{ id: string }>('/branches', {
    fromSnapshot: baseSnapshotId,
    sessionId,
    name: 'm26-vscode-chat-sessions-branch',
  });
}

async function seedChangedFiles(task: PostedScenarioTask): Promise<void> {
  const sessionId = task.response.session_ids[0];
  if (sessionId === undefined) {
    throw new Error('single-task scenario did not return session_ids[0]');
  }
  const filePath = path.join(task.workspacePath, singleTaskScenario.expectedFile);
  await fs.mkdir(path.dirname(filePath), { recursive: true });
  await fs.writeFile(filePath, BASE_CONTENT);
  const base = await createSnapshot(task.workspacePath, sessionId, undefined, 'm26-vscode-base');
  const branch = await createBranch(base.id, sessionId);
  await fs.writeFile(filePath, HEAD_CONTENT);
  await createSnapshot(task.workspacePath, sessionId, branch.id, 'm26-vscode-head');
  await waitFor(
    async () => {
      const files = await listSessionFiles(sessionId);
      return files.items.some(file => file.path === singleTaskScenario.expectedFile)
        ? files
        : undefined;
    },
    10_000,
    'daemon session files to include seeded AgentHarborFS branch diff',
  );
}

describe('Agent Harbor Agent HQ chat sessions', () => {
  let task: PostedScenarioTask | undefined;

  before(async function () {
    this.timeout(90_000);
    await waitForStatusBarText('AH ● connected', 5000);
    task = await postSingleTaskScenario('chat-sessions-m26');
    await waitForTaskActivity(task.taskId, 20_000);
    await seedChangedFiles(task);
  });

  after(async () => {
    await task?.llmMock.stop();
    task = undefined;
  });

  it('e2e_vscode_chat_sessions_appear', async function () {
    this.timeout(30_000);
    if (task === undefined) {
      throw new Error('shared chat sessions task was not created');
    }
    const { state, item } = await waitForChatItem(
      singleTaskScenario.taskAssertionId,
      candidate => candidate.status === 'completed',
      60_000,
    );
    const daemon = await allSidebarTaskHistory(singleTaskScenario.taskAssertionId);
    const daemonSessionIds = daemon.sessions.map(session => session.id).sort();

    expect(state.surface).toBe('both');
    expect(state.registered).toBe(true);
    expect(item.label).toContain(singleTaskScenario.title);
    expect(item.status).toBe('completed');
    expect([...item.sessionIds].sort()).toEqual(daemonSessionIds);
    expect(item.resource).toContain(encodeURIComponent(singleTaskScenario.taskAssertionId));

    await writeEvidence('m26_chat_sessions_appear', {
      taskId: task.taskId,
      daemon,
      chatSessions: state,
    });
  });

  it('e2e_vscode_chat_session_content', async function () {
    this.timeout(30_000);
    if (task === undefined) {
      throw new Error('shared chat sessions task was not created');
    }
    const { item } = await waitForChatItem(singleTaskScenario.taskAssertionId);
    const content = await waitFor(
      async () => {
        const snapshot = await chatSessionContent(item.resource);
        return snapshot.messageCount > 0 &&
          snapshot.messages.some(message => message.text.includes(singleTaskScenario.expectedFile))
          ? snapshot
          : undefined;
      },
      15_000,
      'Agent HQ chat session content to include daemon history',
    );
    const daemon = await allSidebarTaskHistory(singleTaskScenario.taskAssertionId);
    const daemonJson = JSON.stringify(daemon.histories);
    const contentText = content.messages.map(message => message.text).join('\n');

    expect(content.title).toContain(singleTaskScenario.title);
    expect(content.messages.map(message => message.role)).toContain('assistant');
    expect(
      content.messages.every(message => item.sessionIds.includes(message.sessionId ?? '')),
    ).toBe(true);
    expect(contentText).toContain(singleTaskScenario.expectedFile);
    expect(daemonJson).toContain(singleTaskScenario.expectedFile);
    for (const snippet of singleTaskScenario.expectedSnippets) {
      expect(contentText).toContain(snippet);
      expect(daemonJson).toContain(snippet);
    }
    for (const message of content.messages) {
      expect(message.sha256).toBe(crypto.createHash('sha256').update(message.text).digest('hex'));
    }

    await writeEvidence('m26_chat_session_content', {
      taskId: task.taskId,
      daemon,
      content,
    });
  });

  it('e2e_vscode_changed_files_panel', async function () {
    this.timeout(30_000);
    if (task === undefined) {
      throw new Error('shared chat sessions task was not created');
    }
    await waitForChatItem(singleTaskScenario.taskAssertionId);
    const changedFiles = await waitFor(
      async () => {
        const refreshed = await chatSessionsState();
        const candidate = refreshed.items.find(
          row => row.taskId === singleTaskScenario.taskAssertionId,
        );
        return candidate?.changedFiles.some(file => file.path === singleTaskScenario.expectedFile)
          ? candidate.changedFiles
          : undefined;
      },
      15_000,
      'Agent HQ changed files to include daemon session files',
    );
    const expectedBySession = new Map<string, ListSessionFilesResponse>();
    for (const sessionId of new Set(changedFiles.map(file => file.sessionId))) {
      expectedBySession.set(sessionId, await listSessionFiles(sessionId));
    }

    const expectedFiles = Array.from(expectedBySession.values()).flatMap(files => files.items);
    const daemonExpectedFile = expectedFiles.find(
      file => file.path === singleTaskScenario.expectedFile,
    );
    const renderedExpectedFile = changedFiles.find(
      file => file.path === singleTaskScenario.expectedFile,
    );

    expect(daemonExpectedFile).toBeDefined();
    expect(renderedExpectedFile).toBeDefined();
    expect(renderedExpectedFile?.insertions).toBe(daemonExpectedFile?.linesAdded);
    expect(renderedExpectedFile?.deletions).toBe(daemonExpectedFile?.linesRemoved);
    expect(renderedExpectedFile?.status).toBe(daemonExpectedFile?.status);
    expect(renderedExpectedFile?.originalUri).toContain(
      encodeURIComponent(`${renderedExpectedFile?.branchId}-base`),
    );
    expect(renderedExpectedFile?.originalUri).toContain(
      `sessionId%3D${encodeURIComponent(renderedExpectedFile?.sessionId ?? '')}`,
    );
    expect(renderedExpectedFile?.modifiedUri ?? renderedExpectedFile?.uri).toContain(
      singleTaskScenario.expectedFile,
    );

    await writeEvidence('m26_changed_files_panel', {
      taskId: task.taskId,
      expectedBySession: Object.fromEntries(expectedBySession),
      changedFiles,
    });
  });
});
