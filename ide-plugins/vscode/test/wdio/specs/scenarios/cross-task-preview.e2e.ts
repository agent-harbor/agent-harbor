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
  daemonBaseUrl,
  openWorkspaceFolder,
  postEditorScenario,
  waitFor,
  waitForTaskActivity,
  type PostedScenarioTask,
} from '../../helpers/scenario';
import { AgentHarborSidebar } from '../../helpers/webview';
import { waitForStatusBarText } from '../../helpers/workbench';

const crossTaskScenario = {
  scenarioFile: 'cross-task-preview.yaml',
  focusedTaskId: 'ide-task-preview-focused',
  sourceTaskId: 'ide-task-preview-source',
  focusedTitle: 'Focused implementation',
  sourceTitle: 'Preview source',
  prompt: 'Editor M2 manager kickoff: cross task preview',
  previewBranchName: 'branch-preview-task',
  previewPath: 'config.txt',
  previewContent: 'preview-only config=42\n',
  expectedSha256: '628fb0dd740172d96b05aba3badfdf3eed5f15234a89d0f644856263e5addd75',
};

interface SnapshotReference {
  id: string;
  contentId: string;
}

interface AgentHarborFsPreviewState {
  active?: {
    uri: string;
    branchId: string;
    path: string;
    readOnly: true;
    warning: string;
  };
  lastOpen?: {
    requestedUri: string;
    status: 'requested' | 'opened' | 'failed';
    openedUri?: string;
    error?: string;
  };
  lastError?: string;
}

interface AgentHarborFsBranchFileDocument {
  text: string;
  status: number;
  branchId?: string;
  snapshotId?: string;
  path?: string;
}

interface WorkbenchUiState {
  tabLabels: string[];
  tabAriaLabels: string[];
  editorText: string;
  codeLensText: string;
  agentHarborFsAriaLabels: string[];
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
): Promise<SnapshotReference> {
  return postJson<SnapshotReference>('/snapshots', {
    workspacePath,
    sessionId,
    branchId,
    name,
  });
}

async function createBranch(
  baseSnapshotId: string,
  sessionId: string,
  name: string,
): Promise<{ id: string }> {
  return postJson<{ id: string }>('/branches', {
    fromSnapshot: baseSnapshotId,
    sessionId,
    name,
  });
}

function encodeBranchFilePath(filePath: string): string {
  return filePath.split('/').map(encodeURIComponent).join('/');
}

async function readBranchFile(
  branchId: string,
  filePath: string,
): Promise<AgentHarborFsBranchFileDocument> {
  const response = await fetch(
    `${daemonBaseUrl()}/api/v1/branches/${encodeURIComponent(branchId)}/files/${encodeBranchFilePath(
      filePath,
    )}`,
  );
  const text = await response.text();
  if (!response.ok) {
    throw new Error(`readBranchFile failed with HTTP ${response.status}: ${text}`);
  }
  const headerBranchId = response.headers.get('x-ah-branch-id') ?? undefined;
  const snapshotId = response.headers.get('x-ah-snapshot-id') ?? undefined;
  const responsePath = response.headers.get('x-ah-file-path') ?? undefined;
  return {
    text,
    status: response.status,
    ...(headerBranchId !== undefined ? { branchId: headerBranchId } : {}),
    ...(snapshotId !== undefined ? { snapshotId } : {}),
    ...(responsePath !== undefined ? { path: responsePath } : {}),
  };
}

async function agentHarborFsState(): Promise<AgentHarborFsPreviewState> {
  return browser.executeWorkbench(async vscode => {
    return (await vscode.commands.executeCommand(
      'agentHarbor.test.agentharborfs.state',
    )) as AgentHarborFsPreviewState;
  });
}

async function activeEditorUri(): Promise<string> {
  return browser.executeWorkbench(async vscode => {
    const activeDocumentUri = vscode.window.activeTextEditor?.document.uri.toString();
    if (activeDocumentUri !== undefined) {
      return activeDocumentUri;
    }
    const activeTabInput = vscode.window.tabGroups.activeTabGroup.activeTab?.input as
      | { uri?: { toString(): string } }
      | undefined;
    const activeTabUri = activeTabInput?.uri?.toString();
    if (activeTabUri !== undefined) {
      return activeTabUri;
    }
    return vscode.window.visibleTextEditors[0]?.document.uri.toString() ?? '';
  });
}

async function workbenchUiState(): Promise<WorkbenchUiState> {
  await browser.switchToFrame(null);
  return browser.execute(() => {
    const compact = (value: string | null | undefined): string =>
      (value ?? '').replace(/\s+/g, ' ').trim();
    const text = (selector: string): string[] =>
      Array.from(document.querySelectorAll(selector))
        .map(element => compact(element.textContent))
        .filter(Boolean);
    const attr = (selector: string, name: string): string[] =>
      Array.from(document.querySelectorAll(selector))
        .map(element => compact(element.getAttribute(name)))
        .filter(Boolean);
    const allElements = Array.from(document.querySelectorAll('body *'));
    const codeLensText = allElements
      .filter(element => {
        const className =
          typeof element.className === 'string'
            ? element.className
            : String((element as { className?: unknown }).className ?? '');
        const value = compact(element.textContent);
        return (
          className.toLowerCase().includes('codelens') ||
          (value.includes('AgentHarborFS preview') && value.length < 500)
        );
      })
      .map(element => compact(element.textContent))
      .filter(Boolean)
      .join('\n');
    const agentHarborFsAriaLabels = attr('[aria-label]', 'aria-label').filter(
      label =>
        label.includes('agentharborfs://') ||
        label.includes('AgentHarborFS preview') ||
        label.includes('read-only'),
    );

    return {
      tabLabels: text('.tabs-container .tab .label-name, .tab-label .label-name'),
      tabAriaLabels: attr('.tabs-container .tab, [role="tab"]', 'aria-label'),
      editorText: text('.monaco-editor .view-line').join('\n').slice(0, 5000),
      codeLensText,
      agentHarborFsAriaLabels,
    };
  });
}

interface EditorUriState {
  activeTextEditorUri: string;
  activeTabUri: string;
  visibleTextEditorUris: string[];
  tabUris: string[];
}

async function editorUriState(): Promise<EditorUriState> {
  return browser.executeWorkbench(async vscode => {
    const tabUris: string[] = [];
    for (const group of vscode.window.tabGroups.all) {
      for (const tab of group.tabs) {
        const input = tab.input as { uri?: { toString(): string } } | undefined;
        const uri = input?.uri?.toString();
        if (uri !== undefined) {
          tabUris.push(uri);
        }
      }
    }
    const activeTabInput = vscode.window.tabGroups.activeTabGroup.activeTab?.input as
      | { uri?: { toString(): string } }
      | undefined;
    return {
      activeTextEditorUri: vscode.window.activeTextEditor?.document.uri.toString() ?? '',
      activeTabUri: activeTabInput?.uri?.toString() ?? '',
      visibleTextEditorUris: (
        vscode.window.visibleTextEditors as Array<{
          document: { uri: { toString(): string } };
        }>
      ).map(editor => editor.document.uri.toString()),
      tabUris,
    };
  });
}

async function readAgentHarborFsDirectoryEntries(
  uri: string,
): Promise<Array<{ name: string; type: 'directory' | 'file' | 'unknown' }>> {
  return browser.executeWorkbench(async (vscode, uriString) => {
    const entries = await vscode.workspace.fs.readDirectory(vscode.Uri.parse(uriString));
    return entries.map(([name, type]: [string, number]) => {
      let kind: 'directory' | 'file' | 'unknown' = 'unknown';
      if (type === vscode.FileType.Directory) {
        kind = 'directory';
      } else if (type === vscode.FileType.File) {
        kind = 'file';
      }
      return { name, type: kind };
    });
  }, uri);
}

async function readAgentHarborFsDocument(uri: string): Promise<string> {
  return browser.executeWorkbench(async (vscode, uriString) => {
    const document = await vscode.workspace.openTextDocument(vscode.Uri.parse(uriString));
    return document.getText();
  }, uri);
}

async function assertAgentHarborFsWriteRejected(uri: string): Promise<string> {
  return browser.executeWorkbench(async (vscode, uriString) => {
    return Promise.race([
      (async () => {
        try {
          await vscode.workspace.fs.writeFile(vscode.Uri.parse(uriString), new Uint8Array([88]));
          return 'write unexpectedly succeeded';
        } catch (error) {
          return error instanceof Error ? error.message : String(error);
        }
      })(),
      new Promise<string>(resolve => {
        setTimeout(() => resolve('write timed out'), 5000);
      }),
    ]);
  }, uri);
}

function sha256(value: string): string {
  return crypto.createHash('sha256').update(value).digest('hex');
}

describe('Agent Harbor cross-task agentharborfs preview', () => {
  let focusedTask: PostedScenarioTask | undefined;
  let sourceTask: PostedScenarioTask | undefined;

  after(async () => {
    await focusedTask?.llmMock.stop();
    await sourceTask?.llmMock.stop();
    focusedTask = undefined;
    sourceTask = undefined;
  });

  it('e2e_vscode_cross_task_preview', async function () {
    this.timeout(120_000);
    await waitForStatusBarText('AH ● connected', 5000);

    focusedTask = await postEditorScenario('m22-vscode-cross-task-focused', {
      scenarioFile: crossTaskScenario.scenarioFile,
      taskAssertionId: crossTaskScenario.focusedTaskId,
      title: crossTaskScenario.focusedTitle,
      prompt: crossTaskScenario.prompt,
      branchId: 'branch-preview-focused',
    });
    sourceTask = await postEditorScenario('m22-vscode-cross-task-source', {
      scenarioFile: crossTaskScenario.scenarioFile,
      taskAssertionId: crossTaskScenario.sourceTaskId,
      title: crossTaskScenario.sourceTitle,
      prompt: crossTaskScenario.prompt,
      branchId: crossTaskScenario.previewBranchName,
    });

    const sourceSessionId = sourceTask.response.session_ids[0];
    if (!sourceSessionId) {
      throw new Error('source task did not return session_ids[0]');
    }

    await fs.writeFile(path.join(sourceTask.workspacePath, crossTaskScenario.previewPath), '');
    const base = await createSnapshot(
      sourceTask.workspacePath,
      sourceSessionId,
      undefined,
      'm22-cross-task-base',
    );
    const branch = await createBranch(
      base.id,
      sourceSessionId,
      crossTaskScenario.previewBranchName,
    );
    await fs.writeFile(
      path.join(sourceTask.workspacePath, crossTaskScenario.previewPath),
      crossTaskScenario.previewContent,
    );
    await createSnapshot(
      sourceTask.workspacePath,
      sourceSessionId,
      branch.id,
      'm22-cross-task-head',
    );

    await openWorkspaceFolder(focusedTask.workspacePath);
    const sidebar = await AgentHarborSidebar.open();
    await sidebar.waitForTask(crossTaskScenario.focusedTaskId, 20_000);
    await sidebar.waitForTask(crossTaskScenario.sourceTaskId, 20_000);
    await sidebar.clickTask(crossTaskScenario.focusedTaskId);
    await waitForTaskActivity(focusedTask.taskId, 25_000);
    await waitForTaskActivity(sourceTask.taskId, 25_000);

    const cardPreviewUri = `agentharborfs://${crossTaskScenario.previewBranchName}/${crossTaskScenario.previewPath}`;
    const normalizedPreviewUri = `agentharborfs://${branch.id}/${crossTaskScenario.previewPath}`;
    const before = await waitFor(
      async () => {
        const state = await sidebar.state();
        const previewCard = state.timelineCards.find(
          card => card.agentHarborFsUri === cardPreviewUri,
        );
        return state.selectedTaskId === crossTaskScenario.focusedTaskId && previewCard
          ? { state, previewCard }
          : undefined;
      },
      20_000,
      'focused sidebar timeline to include source task agentharborfs preview card',
    );

    await sidebar.clickTimelineCardByAgentHarborFsUri(cardPreviewUri);
    let previewOpenDiagnostic = '';
    const opened = await waitFor(
      async () => {
        const [uri, editorState, sidebarState, uiState] = await Promise.all([
          activeEditorUri(),
          editorUriState(),
          sidebar.state(),
          workbenchUiState(),
        ]);
        const agentHarborFsPreviewState = await agentHarborFsState();
        previewOpenDiagnostic = JSON.stringify({
          activeEditorUri: uri,
          editorState,
          uiState,
          agentHarborFsPreviewState,
          sidebarError: sidebarState.error,
          lastAgentHarborFsPreviewUri: sidebarState.lastAgentHarborFsPreviewUri,
          lastAgentHarborFsPreviewStatus: sidebarState.lastAgentHarborFsPreviewStatus,
          lastAgentHarborFsPreviewError: sidebarState.lastAgentHarborFsPreviewError,
        });
        if (
          uri === normalizedPreviewUri ||
          editorState.visibleTextEditorUris.includes(normalizedPreviewUri) ||
          editorState.tabUris.includes(normalizedPreviewUri) ||
          (sidebarState.lastAgentHarborFsPreviewStatus === 'opened' &&
            uiState.tabLabels.includes(crossTaskScenario.previewPath) &&
            [uiState.codeLensText, ...uiState.agentHarborFsAriaLabels]
              .join('\n')
              .includes(`${branch.id}/${crossTaskScenario.previewPath}`))
        ) {
          return normalizedPreviewUri;
        }
        throw new Error(previewOpenDiagnostic);
      },
      10_000,
      'agentharborfs preview editor to open',
    );

    const previewText = await readAgentHarborFsDocument(opened);
    const daemonFile = await readBranchFile(branch.id, crossTaskScenario.previewPath);
    const branchRootEntries = await readAgentHarborFsDirectoryEntries(
      `agentharborfs://${branch.id}/`,
    );
    const agentHarborFsRootEntries = await readAgentHarborFsDirectoryEntries('agentharborfs:/');
    const writeError = await assertAgentHarborFsWriteRejected(opened);
    const codeLensState = await waitFor(
      async () => {
        const state = await workbenchUiState();
        const renderedWarning = [state.codeLensText, ...state.agentHarborFsAriaLabels].join('\n');
        return renderedWarning.includes('read-only') && renderedWarning.includes(branch.id)
          ? state
          : undefined;
      },
      10_000,
      'agentharborfs preview CodeLens warning rendered in the active editor UI',
    );
    const previewState = await agentHarborFsState();
    const after = await sidebar.state();

    expect(before.state.selectedTaskId).toBe(crossTaskScenario.focusedTaskId);
    expect(before.previewCard.sessionId.length).toBeGreaterThan(0);
    expect(opened).toBe(normalizedPreviewUri);
    expect(
      [codeLensState.codeLensText, ...codeLensState.agentHarborFsAriaLabels].join('\n'),
    ).toContain('read-only');
    expect(
      [codeLensState.codeLensText, ...codeLensState.agentHarborFsAriaLabels].join('\n'),
    ).toContain(branch.id);
    expect(writeError.toLowerCase()).toMatch(/permission|read-only/);
    expect(after.selectedTaskId).toBe(crossTaskScenario.focusedTaskId);
    expect(previewText).toBe(daemonFile.text);
    expect(sha256(previewText)).toBe(crossTaskScenario.expectedSha256);
    expect(sha256(daemonFile.text)).toBe(crossTaskScenario.expectedSha256);
    expect(daemonFile.branchId).toBe(branch.id);
    expect(daemonFile.path).toBe(crossTaskScenario.previewPath);
    expect(branchRootEntries).toContainEqual({
      name: crossTaskScenario.previewPath,
      type: 'file',
    });
    expect(agentHarborFsRootEntries).toContainEqual({ name: branch.id, type: 'directory' });

    await writeEvidence('m22_vscode_cross_task_preview', {
      focusedTask: {
        taskId: focusedTask.taskId,
        assertionId: crossTaskScenario.focusedTaskId,
        workspacePath: focusedTask.workspacePath,
      },
      sourceTask: {
        taskId: sourceTask.taskId,
        assertionId: crossTaskScenario.sourceTaskId,
        workspacePath: sourceTask.workspacePath,
        sessionId: sourceSessionId,
      },
      branch,
      cardPreviewUri,
      normalizedPreviewUri,
      before: before.state,
      after,
      previewState,
      codeLensState,
      branchRootEntries,
      agentHarborFsRootEntries,
      daemonFile,
      previewHash: sha256(previewText),
      writeError,
    });
  });
});
