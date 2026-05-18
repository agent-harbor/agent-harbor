/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import fs from 'node:fs/promises';
import path from 'node:path';

import { browser, expect } from '@wdio/globals';

import { writeEvidence } from '../../helpers/artifacts';
import {
  allSidebarTaskHistory,
  createAgentFsBranch,
  createSnapshot,
  daemonBaseUrl,
  getTaskSessions,
  postSingleTaskScenario,
  waitFor,
  waitForTaskActivity,
  type AgentFsBranchInfo,
  type PostedScenarioTask,
} from '../../helpers/scenario';
import { AgentHarborSidebar } from '../../helpers/webview';
import { waitForStatusBarText } from '../../helpers/workbench';

type WorkspaceMode =
  | 'window-per-task'
  | 'multi-root-worktrees'
  | 'protocol-branch-workspace'
  | 'single-window-live-retarget';

interface WorkspaceFocusResult {
  action: string;
  taskId?: string;
  branchId?: string;
  branchPath: string;
  folderUri: string;
  workspaceFolderEventDelta: number;
}

interface WorkspaceDiagnostics {
  mode: WorkspaceMode;
  focused?: {
    taskId?: string;
    branchId?: string;
    branchPath: string;
    folderUri: string;
  };
  workspaceFolderEvents: number;
  lastFocus?: WorkspaceFocusResult;
}

interface LiveRetargetDiagnostics {
  retargetCallCount: number;
  lastDecision?: unknown;
}

interface ExtensionEvidence {
  kind?: string;
  timestamp?: string;
  [key: string]: unknown;
}

interface ProtocolWorkspaceFocusEvidence extends ExtensionEvidence {
  kind: 'protocol-workspace-focus';
  phase: string;
  mode: WorkspaceMode;
  workspaceFolderUris: string[];
  result: WorkspaceFocusResult;
}

interface ProtocolWorkspaceUpdateEvidence extends ExtensionEvidence {
  kind: 'protocol-workspace-update-returned';
  mode: WorkspaceMode;
  branchId: string;
  uri: string;
  added: boolean;
  workspaceFolderUris: string[];
}

interface BranchesResponse {
  branches: Array<{ id: string; sessionId?: string; session_id?: string }>;
}

function isWorkbenchReloadError(error: unknown): boolean {
  const message = error instanceof Error ? error.message : String(error);
  return (
    message.includes('Connection closed. Code: 1006') ||
    message.includes('invalid session id') ||
    message.includes('target frame detached') ||
    message.includes('browser has closed the connection') ||
    message.includes('not connected to DevTools') ||
    message.includes('Agent Harbor webview did not mount') ||
    message.includes('Remote command timeout exceeded') ||
    message.includes('ECONNREFUSED') ||
    message === 'Timeout'
  );
}

function artifactDir(): string {
  const dir = process.env['AH_VSCODE_E2E_ARTIFACT_DIR'];
  if (!dir) {
    throw new Error('AH_VSCODE_E2E_ARTIFACT_DIR was not configured by the WDIO harness');
  }
  return dir;
}

function evidenceTimestamp(evidence: ExtensionEvidence): number {
  const raw = typeof evidence.timestamp === 'string' ? evidence.timestamp : '';
  const parsed = Date.parse(raw);
  return Number.isFinite(parsed) ? parsed : 0;
}

async function extensionEvidenceFiles(): Promise<string[]> {
  const dir = artifactDir();
  const entries = await fs.readdir(dir).catch(() => []);
  return entries
    .filter(name => name.startsWith('extension-') && name.endsWith('.json'))
    .map(name => path.join(dir, name));
}

async function clearExtensionEvidence(): Promise<void> {
  await Promise.all(
    (await extensionEvidenceFiles()).map(file => fs.rm(file, { force: true }).catch(() => {})),
  );
}

async function readExtensionEvidence(): Promise<ExtensionEvidence[]> {
  const evidence: ExtensionEvidence[] = [];
  for (const file of await extensionEvidenceFiles()) {
    try {
      evidence.push(JSON.parse(await fs.readFile(file, 'utf8')) as ExtensionEvidence);
    } catch {
      // Ignore partially written evidence files; the wait loop will retry.
    }
  }
  return evidence.sort((left, right) => evidenceTimestamp(left) - evidenceTimestamp(right));
}

async function waitForExtensionEvidence<T extends ExtensionEvidence>(
  predicate: (evidence: ExtensionEvidence) => evidence is T,
  timeoutMs: number,
  description: string,
): Promise<T> {
  return waitFor(
    async () => (await readExtensionEvidence()).find(predicate),
    timeoutMs,
    description,
  );
}

function protocolFocusEvidenceFor(
  branchId: string,
): (evidence: ExtensionEvidence) => evidence is ProtocolWorkspaceFocusEvidence {
  return (evidence): evidence is ProtocolWorkspaceFocusEvidence => {
    const result = evidence['result'] as Partial<WorkspaceFocusResult> | undefined;
    return (
      evidence.kind === 'protocol-workspace-focus' &&
      evidence['phase'] === 'focused' &&
      result?.branchId === branchId
    );
  };
}

function protocolUpdateReturnedEvidenceFor(
  branchId: string,
): (evidence: ExtensionEvidence) => evidence is ProtocolWorkspaceUpdateEvidence {
  return (evidence): evidence is ProtocolWorkspaceUpdateEvidence =>
    evidence.kind === 'protocol-workspace-update-returned' &&
    evidence['branchId'] === branchId &&
    evidence['added'] === true;
}

function deprecatedAliasWarningEvidenceFor(
  branchId: string,
): (evidence: ExtensionEvidence) => evidence is ExtensionEvidence {
  return (evidence): evidence is ExtensionEvidence =>
    evidence.kind === 'deprecated-live-retarget-alias-warning' &&
    evidence['configuredWorkspaceMode'] === 'single-window-live-retarget' &&
    evidence['mode'] === 'protocol-branch-workspace' &&
    evidence['branchId'] === branchId;
}

async function setWorkspaceMode(mode: WorkspaceMode): Promise<void> {
  await browser.executeWorkbench(async (vscode, selectedMode) => {
    await vscode.workspace
      .getConfiguration('agentHarbor')
      .update('workspaceMode', selectedMode, vscode.ConfigurationTarget.Global);
  }, mode);
}

async function assertFileWorkspaceFolder(): Promise<void> {
  await browser.executeWorkbench(async vscode => {
    const folders = vscode.workspace.workspaceFolders ?? [];
    if (!folders.some((folder: { uri: { scheme: string } }) => folder.uri.scheme === 'file')) {
      throw new Error('WDIO harness did not open a file workspace folder');
    }
  });
}

async function resetLiveRetargetState(): Promise<void> {
  await browser.executeWorkbench(async vscode => {
    await vscode.commands.executeCommand('agentHarbor.test.liveRetarget.reset');
  });
}

async function clickSidebarTaskAllowingReload(
  sidebar: AgentHarborSidebar,
  taskId: string,
): Promise<void> {
  try {
    await sidebar.inWebview(async () => {
      const clicked = await browser.execute(selectedTaskId => {
        const row = Array.from(document.querySelectorAll('[data-testid="active-task-row"]')).find(
          element => element.getAttribute('data-task-id') === selectedTaskId,
        );
        if (!(row instanceof HTMLElement)) {
          return false;
        }
        const target = row.querySelector('.ah-task-row-main');
        const clickable = target instanceof HTMLElement ? target : row;
        clickable.scrollIntoView({ block: 'center', inline: 'nearest' });
        clickable.dispatchEvent(
          new MouseEvent('click', { bubbles: true, cancelable: true, view: window }),
        );
        return true;
      }, taskId);
      if (!clicked) {
        throw new Error(`task row not found: ${taskId}`);
      }
    });
  } catch (error) {
    if (!isWorkbenchReloadError(error)) {
      throw error;
    }
  }
}

async function waitForSidebarTaskBranch(
  sidebar: AgentHarborSidebar,
  taskId: string,
  branchId: string,
): Promise<void> {
  await browser.waitUntil(
    async () =>
      sidebar.inWebview(async () =>
        browser.execute(
          (selectedTaskId, expectedBranchId) => {
            const row = Array.from(
              document.querySelectorAll('[data-testid="active-task-row"]'),
            ).find(element => element.getAttribute('data-task-id') === selectedTaskId);
            return row?.getAttribute('data-branch-id') === expectedBranchId;
          },
          taskId,
          branchId,
        ),
      ),
    {
      timeout: 15_000,
      interval: 200,
      timeoutMsg: `task ${taskId} did not render BranchFS id ${branchId}`,
    },
  );
}

async function workspaceDiagnostics(): Promise<WorkspaceDiagnostics> {
  return browser.executeWorkbench(async vscode => {
    return (await vscode.commands.executeCommand(
      'agentHarbor.test.workspaceFolders.state',
    )) as WorkspaceDiagnostics;
  });
}

async function liveRetargetDiagnostics(): Promise<LiveRetargetDiagnostics> {
  return browser.executeWorkbench(async vscode => {
    return (await vscode.commands.executeCommand(
      'agentHarbor.test.liveRetarget.state',
    )) as LiveRetargetDiagnostics;
  });
}

async function listSessionBranches(sessionId: string): Promise<BranchesResponse> {
  const response = await fetch(
    `${daemonBaseUrl()}/api/v1/branches?sessionId=${encodeURIComponent(sessionId)}`,
  );
  const body = await response.text();
  if (!response.ok) {
    throw new Error(`list session branches failed with HTTP ${response.status}: ${body}`);
  }
  return JSON.parse(body) as BranchesResponse;
}

async function taskBranchId(taskAssertionId: string): Promise<string> {
  return waitFor(
    async () => {
      const sidebar = await allSidebarTaskHistory(taskAssertionId);
      const directBranchId = sidebar.sessions
        .map(session => {
          const record = session as typeof session & {
            agentfsBranchId?: string;
            agentfs_branch_id?: string;
          };
          return record.agentfsBranchId ?? record.agentfs_branch_id;
        })
        .find((value): value is string => typeof value === 'string' && value.length > 0);
      if (directBranchId !== undefined) {
        return directBranchId;
      }
      for (const session of sidebar.sessions) {
        const branches = await listSessionBranches(session.id);
        const branch = branches.branches.find(candidate => {
          const raw = candidate as typeof candidate & { session_id?: string };
          return (candidate.sessionId ?? raw.session_id ?? session.id) === session.id;
        });
        if (branch !== undefined) {
          return branch.id;
        }
      }
      const direct = await getTaskSessions(taskAssertionId).catch(() => undefined);
      for (const session of direct?.sessions ?? []) {
        const branches = await listSessionBranches(session.id);
        const branch = branches.branches[0];
        if (branch !== undefined) {
          return branch.id;
        }
      }
      return undefined;
    },
    15_000,
    `task ${taskAssertionId} to expose an AgentFS branch id`,
  );
}

async function seedTaskBranch(task: PostedScenarioTask, name: string): Promise<AgentFsBranchInfo> {
  const sessionId = task.response.session_ids[0];
  if (sessionId === undefined) {
    throw new Error(`task ${task.taskId} did not create a root session`);
  }
  const base = await createSnapshot({
    workspacePath: task.workspacePath,
    sessionId,
    name: `${name}-base`,
  });
  return createAgentFsBranch({
    fromSnapshot: base.id,
    name,
    sessionId,
  });
}

describe('Agent Harbor BranchFS protocol workspace mode', () => {
  let tasks: PostedScenarioTask[] = [];

  before(async function () {
    this.timeout(90_000);
    await waitForStatusBarText('AH ● connected', 10_000);
  });

  beforeEach(async function () {
    this.timeout(60_000);
    await assertFileWorkspaceFolder();
    await clearExtensionEvidence();
    await resetLiveRetargetState();
    tasks = [];
  });

  afterEach(async function () {
    this.timeout(60_000);
    for (const task of tasks) {
      await task.llmMock.stop();
      await fs.rm(task.workspacePath, { recursive: true, force: true });
    }
    tasks = [];
  });

  it('e2e_vscode_protocol_branch_workspace_focus', async function () {
    this.timeout(300_000);
    const first = await postSingleTaskScenario('m50-protocol-a', {
      taskAssertionId: 'm50-protocol-a',
      title: 'Protocol workspace A',
    });
    const second = await postSingleTaskScenario('m50-protocol-b', {
      taskAssertionId: 'm50-protocol-b',
      title: 'Protocol workspace B',
    });
    tasks.push(first, second);
    await waitForTaskActivity(first.taskId, 60_000);
    await waitForTaskActivity(second.taskId, 60_000);
    const firstBranch = await seedTaskBranch(first, 'm50-protocol-a-branch');
    const secondBranch = await seedTaskBranch(second, 'm50-protocol-b-branch');
    const firstBranchId = await taskBranchId('m50-protocol-a');
    const secondBranchId = await taskBranchId('m50-protocol-b');
    expect(firstBranchId).toBe(firstBranch.id);
    expect(secondBranchId).toBe(secondBranch.id);

    await setWorkspaceMode('protocol-branch-workspace');
    const protocolBeforeSwitch = await workspaceDiagnostics();
    expect(protocolBeforeSwitch.mode).toBe('protocol-branch-workspace');
    await setWorkspaceMode('single-window-live-retarget');
    const aliasBeforeSwitch = await workspaceDiagnostics();
    const liveRetargetBeforeSwitch = await liveRetargetDiagnostics();
    expect(aliasBeforeSwitch.mode).toBe('protocol-branch-workspace');
    expect(liveRetargetBeforeSwitch.retargetCallCount).toBe(0);

    const sidebar = await AgentHarborSidebar.open();
    await sidebar.waitForTask('m50-protocol-a', 30_000);
    await sidebar.waitForTask('m50-protocol-b', 30_000);
    await waitForSidebarTaskBranch(sidebar, 'm50-protocol-a', firstBranchId);
    await waitForSidebarTaskBranch(sidebar, 'm50-protocol-b', secondBranchId);

    await clickSidebarTaskAllowingReload(sidebar, 'm50-protocol-b');
    const aliasWarningEvidence = await waitForExtensionEvidence(
      deprecatedAliasWarningEvidenceFor(secondBranchId),
      30_000,
      `deprecated live-retarget alias warning evidence for ${secondBranchId}`,
    );
    const focusEvidence = await waitForExtensionEvidence(
      protocolFocusEvidenceFor(secondBranchId),
      45_000,
      `extension protocol workspace focus evidence for ${secondBranchId}`,
    );
    const updateEvidence = await waitForExtensionEvidence(
      protocolUpdateReturnedEvidenceFor(secondBranchId),
      30_000,
      `extension protocol workspace update evidence for ${secondBranchId}`,
    );
    expect(focusEvidence.mode).toBe('protocol-branch-workspace');
    expect(focusEvidence.result.branchId).toBe(secondBranchId);
    expect(focusEvidence.result.folderUri).toBe(`agentfs://branches/${secondBranchId}/`);
    expect(focusEvidence.result.action).toContain('protocol-folder');
    expect(focusEvidence.workspaceFolderUris).toContain(`agentfs://branches/${secondBranchId}/`);
    expect(updateEvidence.uri).toBe(`agentfs://branches/${secondBranchId}/`);
    expect(updateEvidence.workspaceFolderUris).toContain(`agentfs://branches/${secondBranchId}/`);

    const forbiddenRetargetEvidence = (await readExtensionEvidence()).filter(
      evidence =>
        evidence.kind === 'live-retarget-focus-called' || evidence.kind === 'sandbox-retarget-call',
    );
    expect(forbiddenRetargetEvidence.length).toBe(0);

    await writeEvidence('e2e_vscode_protocol_branch_workspace_focus', {
      first,
      second,
      firstBranchId,
      secondBranchId,
      aliasBeforeSwitch,
      protocolBeforeSwitch,
      liveRetargetBeforeSwitch,
      aliasWarningEvidence,
      updateEvidence,
      focusEvidence,
      forbiddenRetargetEvidence,
    });
  });
});
