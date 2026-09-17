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
  postSingleTaskScenario,
  singleTaskScenario,
  waitFor,
  waitForTaskActivity,
  type PostedScenarioTask,
} from '../../helpers/scenario';
import { waitForStatusBarText } from '../../helpers/workbench';

interface SessionFileMetadata {
  path: string;
  status: string;
  sessionId: string;
  baseSnapshot: { id: string; contentId: string };
  snapshot: { id: string; contentId: string };
}

interface ListSessionFilesResponse {
  items: SessionFileMetadata[];
  total: number;
  baseSnapshot: { id: string; contentId: string };
  snapshot: { id: string; contentId: string };
}

const BASE_CONTENT = `pub fn greeting() -> &'static str {
    "hello"
}
`;
const HEAD_CONTENT = `pub fn greeting() -> &'static str {
    "hello from agent harbor"
}
`;

interface ScmDiagnostics {
  active?: {
    taskId: string;
    sessionId: string;
    branchId: string;
    rootPath: string;
    baseSnapshotId: string;
    baseContentId: string;
    snapshotId: string;
    snapshotContentId: string;
    resourceCount: number;
    resources: Array<{
      path: string;
      status: string;
      branchId: string;
      resourceUri: string;
      originalUri: string;
      baseSnapshotId: string;
      baseContentId: string;
      snapshotId: string;
      snapshotContentId: string;
    }>;
  };
  lastError?: string;
  lastCheckpoint?: {
    sessionId: string;
    branchId?: string;
    message: string;
    snapshot: { id: string; contentId: string };
    baseSnapshot?: { id: string; contentId: string };
    recorded: boolean;
  };
}

async function scmDiagnostics(): Promise<ScmDiagnostics> {
  return browser.executeWorkbench(async vscode => {
    return (await vscode.commands.executeCommand(
      'agentHarbor.test.scm.activeState',
    )) as ScmDiagnostics;
  });
}

async function scmFullDiagnostics(): Promise<ScmDiagnostics> {
  return browser.executeWorkbench(async vscode => {
    return (await vscode.commands.executeCommand(
      'agentHarbor.test.scm.cachedState',
    )) as ScmDiagnostics;
  });
}

function isWorkbenchReloadError(error: unknown): boolean {
  const message = error instanceof Error ? error.message : String(error);
  return (
    message.includes('Connection closed. Code: 1006') ||
    message.includes('invalid session id') ||
    message.includes('target frame detached') ||
    message.includes('browser has closed the connection') ||
    message.includes('not connected to DevTools') ||
    message.includes('ECONNREFUSED') ||
    message === 'Timeout'
  );
}

async function workspaceFolderPaths(): Promise<string[]> {
  return browser.executeWorkbench(async vscode =>
    (vscode.workspace.workspaceFolders ?? []).map(
      (folder: { uri: { scheme: string; fsPath: string } }) =>
        folder.uri.scheme === 'file' ? folder.uri.fsPath : folder.uri.toString(),
    ),
  );
}

async function waitForWorkspaceFolderPath(workspacePath: string): Promise<void> {
  await waitFor(
    async () => {
      const folders = await workspaceFolderPaths();
      return folders.includes(workspacePath) ? true : undefined;
    },
    15_000,
    `VS Code workspace folder ${workspacePath}`,
  );
}

async function addWorkspaceFolder(workspacePath: string): Promise<void> {
  await browser.executeWorkbench(async (vscode, folderPath) => {
    const count = vscode.workspace.workspaceFolders?.length ?? 0;
    const updated = vscode.workspace.updateWorkspaceFolders(count, 0, {
      uri: vscode.Uri.file(folderPath),
      name: 'Agent Harbor SCM task',
    });
    if (!updated) {
      throw new Error(`failed to add SCM workspace folder: ${folderPath}`);
    }
  }, workspacePath);
  await waitForWorkspaceFolderPath(workspacePath);
}

async function recoverWorkbenchAfterWorkspaceOpen(workspacePath: string): Promise<void> {
  try {
    await waitForWorkspaceFolderPath(workspacePath);
    return;
  } catch (error) {
    if (!isWorkbenchReloadError(error)) {
      throw error;
    }
  }

  let lastError: unknown;
  for (const delayMs of [1500, 2500]) {
    await browser.pause(delayMs);
    try {
      await browser.reloadSession();
      await waitForStatusBarText('AH ● connected', 30_000);
      await waitForWorkspaceFolderPath(workspacePath);
      return;
    } catch (error) {
      if (!isWorkbenchReloadError(error)) {
        throw error;
      }
      lastError = error;
    }
  }

  throw lastError instanceof Error ? lastError : new Error(String(lastError));
}

async function waitForScmState(
  workspacePath?: string,
): Promise<Required<Pick<ScmDiagnostics, 'active'>>['active']> {
  const deadline = Date.now() + 45_000;
  let lastError: unknown;

  while (Date.now() < deadline) {
    try {
      const state = await scmDiagnostics();
      const active = state.active;
      if (active && active.resourceCount > 0 && active.branchId.length > 0) {
        return active;
      }
    } catch (error) {
      lastError = error;
      if (!isWorkbenchReloadError(error) || workspacePath === undefined) {
        throw error;
      }
      await recoverWorkbenchAfterWorkspaceOpen(workspacePath);
    }
    await browser.pause(200);
  }

  throw new Error(
    `Timed out waiting for Agent Harbor SCM source control to list daemon files: ${String(
      lastError ?? 'no match',
    )}`,
  );
}

async function openScmView(): Promise<void> {
  await browser.executeWorkbench(async vscode => {
    await vscode.commands.executeCommand('workbench.view.scm');
    await vscode.commands.executeCommand('workbench.scm.focus');
  });
  await browser.switchToFrame(null);
  await browser.execute(() => {
    const item = Array.from(document.querySelectorAll('[aria-label]')).find(element =>
      element.getAttribute('aria-label')?.startsWith('Source Control'),
    );
    if (item instanceof HTMLElement) {
      item.click();
      return true;
    }
    return false;
  });
  await browser.pause(250);
}

async function scmViewText(): Promise<string> {
  await browser.switchToFrame(null);
  return browser.execute(() => {
    const snippets: string[] = [];
    const visit = (root: Document | ShadowRoot | Element) => {
      snippets.push(root.textContent ?? '');
      if (root instanceof Element) {
        const ariaLabel = root.getAttribute('aria-label');
        if (ariaLabel) {
          snippets.push(ariaLabel);
        }
        const title = root.getAttribute('title');
        if (title) {
          snippets.push(title);
        }
      }
      const queryRoot = root instanceof Element ? root : root;
      for (const element of Array.from(queryRoot.querySelectorAll('[aria-label], [title]'))) {
        const ariaLabel = element.getAttribute('aria-label');
        if (ariaLabel) {
          snippets.push(ariaLabel);
        }
        const title = element.getAttribute('title');
        if (title) {
          snippets.push(title);
        }
      }
      for (const element of Array.from(queryRoot.querySelectorAll('*'))) {
        if (element.shadowRoot !== null) {
          visit(element.shadowRoot);
        }
      }
    };
    visit(document);
    return snippets.join(' ').replace(/\s+/g, ' ').trim();
  });
}

async function waitForScmViewText(...snippets: string[]): Promise<string> {
  await openScmView();
  let lastText = '';
  try {
    return await waitFor(
      async () => {
        lastText = await scmViewText();
        return snippets.every(snippet => lastText.includes(snippet)) ? lastText : undefined;
      },
      10_000,
      `SCM view text to contain ${snippets.join(', ')}`,
    );
  } catch (error) {
    const message = error instanceof Error ? error.message : String(error);
    throw new Error(`${message}; last SCM view text sample: ${lastText.slice(0, 1000)}`);
  }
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
    name: 'm21-vscode-scm-branch',
  });
}

async function readSessionFileText(
  sessionId: string,
  filePath: string,
  snapshotId: string,
): Promise<string> {
  const encodedPath = filePath.split('/').map(encodeURIComponent).join('/');
  const response = await fetch(
    `${daemonBaseUrl()}/api/v1/sessions/${encodeURIComponent(
      sessionId,
    )}/files/content/${encodedPath}?snapshotId=${encodeURIComponent(snapshotId)}`,
  );
  const text = await response.text();
  if (!response.ok) {
    throw new Error(`readSessionFileText failed with HTTP ${response.status}: ${text}`);
  }
  return text;
}

async function openDocument(uri: string): Promise<string> {
  return browser.executeWorkbench(async (vscode, uriString) => {
    const document = await vscode.workspace.openTextDocument(vscode.Uri.parse(uriString));
    await vscode.window.showTextDocument(document);
    return document.getText();
  }, uri);
}

async function quickDiffOriginal(resourceUri: string): Promise<string | undefined> {
  return browser.executeWorkbench(async (vscode, uriString) => {
    return (await vscode.commands.executeCommand('agentHarbor.test.scm.quickDiff', uriString)) as
      | string
      | undefined;
  }, resourceUri);
}

async function submitScmInput(message: string): Promise<void> {
  await openScmView();
  await browser.executeWorkbench(async (vscode, inputMessage) => {
    await vscode.commands.executeCommand('agentHarbor.test.scm.submitInput', inputMessage);
  }, message);
}

function sha256(value: string): string {
  return crypto.createHash('sha256').update(value).digest('hex');
}

describe('Agent Harbor per-task SCM provider', () => {
  let task: PostedScenarioTask | undefined;
  let branchId: string | undefined;

  before(async function () {
    this.timeout(90_000);
    await waitForStatusBarText('AH ● connected', 5000);
    task = await postSingleTaskScenario('m21-vscode-scm');
    await waitForTaskActivity(task.taskId, 20_000);
    const sessionId = task.response.session_ids[0];
    if (!sessionId) {
      throw new Error('single-task scenario did not return session_ids[0]');
    }
    await fs.writeFile(
      path.join(task.workspacePath, singleTaskScenario.expectedFile),
      BASE_CONTENT,
    );
    const base = await createSnapshot(task.workspacePath, sessionId, undefined, 'm21-vscode-base');
    const branch = await createBranch(base.id, sessionId);
    branchId = branch.id;
    await fs.writeFile(
      path.join(task.workspacePath, singleTaskScenario.expectedFile),
      HEAD_CONTENT,
    );
    await createSnapshot(task.workspacePath, sessionId, branch.id, 'm21-vscode-head');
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
    await addWorkspaceFolder(task.workspacePath);
    await recoverWorkbenchAfterWorkspaceOpen(task.workspacePath);
    await waitForScmState(task.workspacePath);
  });

  after(async () => {
    await task?.llmMock.stop();
    task = undefined;
  });

  it('e2e_vscode_scm_lists_agent_edits', async function () {
    this.timeout(30_000);
    const active = await waitForScmState();
    const daemonFiles = await listSessionFiles(active.sessionId);
    const daemonPaths = daemonFiles.items.map(file => file.path).sort();
    const scmPaths = active.resources.map(resource => resource.path).sort();

    await waitForScmViewText('Source Control', 'pending changes');

    expect(active.taskId).toBe(singleTaskScenario.taskAssertionId);
    expect(active.branchId).toBe(branchId);
    expect(active.rootPath).toBe(task!.workspacePath);
    expect(scmPaths).toEqual(daemonPaths);
    expect(active.resources.every(resource => resource.branchId === active.branchId)).toBe(true);
    expect(
      active.resources.every(resource => resource.resourceUri.includes(task!.workspacePath)),
    ).toBe(true);

    await writeEvidence('m21_vscode_scm_lists_agent_edits', {
      scm: active,
      daemonFiles,
      scmViewText: await scmViewText(),
    });
  });

  it('e2e_vscode_quickdiff_gutter', async function () {
    this.timeout(30_000);
    const active = await waitForScmState();
    const resource = active.resources.find(item => item.path === singleTaskScenario.expectedFile);
    expect(resource).toBeDefined();

    await openDocument(resource!.resourceUri);
    const originalUri = await quickDiffOriginal(resource!.resourceUri);
    expect(originalUri).toBe(resource!.originalUri);
    expect(originalUri).toContain(
      `agentharborfs://branch-bases/${branchId}/${singleTaskScenario.expectedFile}`,
    );
    expect(originalUri).toContain(resource!.baseSnapshotId);
    expect(decodeURIComponent(originalUri!)).toContain(resource!.baseContentId);

    const originalText = await openDocument(originalUri!);
    const baseText = await readSessionFileText(
      active.sessionId,
      resource!.path,
      resource!.baseSnapshotId,
    );
    const liveText = await fs.readFile(path.join(task!.workspacePath, resource!.path), 'utf8');

    expect(sha256(originalText)).toBe(sha256(baseText));
    expect(sha256(originalText)).not.toBe(sha256(liveText));

    const hasDirtyDiffGutter = await waitFor(
      async () => {
        await openDocument(resource!.resourceUri);
        const clickedMarker = await browser.execute(() => {
          const marker = document.querySelector(
            '.dirty-diff-glyph, .dirty-diff-modified, .dirty-diff-added, .dirty-diff-deleted',
          );
          if (!marker) {
            return undefined;
          }
          marker.dispatchEvent(new MouseEvent('click', { bubbles: true }));
          return true;
        });
        if (clickedMarker) {
          return true;
        }
        return browser.executeWorkbench(async vscode => {
          for (const command of [
            'editor.action.dirtydiff.next',
            'workbench.action.editor.nextChange',
          ]) {
            try {
              await vscode.commands.executeCommand(command);
              const editor = vscode.window.activeTextEditor;
              if (editor?.document.uri.scheme === 'file') {
                return true;
              }
            } catch {
              // Try the next built-in dirty-diff/navigation command.
            }
          }
          return undefined;
        });
      },
      10_000,
      'VS Code dirty-diff gutter marker',
    );
    expect(hasDirtyDiffGutter).toBe(true);

    await writeEvidence('m21_vscode_quickdiff_gutter', {
      resource,
      originalUri,
      baseHash: sha256(baseText),
      originalHash: sha256(originalText),
      liveHash: sha256(liveText),
    });
  });

  it('e2e_vscode_scm_checkpoint', async function () {
    this.timeout(30_000);
    const before = await waitForScmState();
    const message = `M21 VS Code checkpoint ${Date.now()}`;

    await submitScmInput(message);
    const after = await waitFor(
      async () => {
        const state = await scmFullDiagnostics();
        return state.lastCheckpoint?.message === message && state.active
          ? { checkpoint: state.lastCheckpoint, active: state.active }
          : undefined;
      },
      15_000,
      'SCM input checkpoint to be recorded by daemon',
    );

    expect(after.checkpoint.recorded).toBe(true);
    expect(after.checkpoint.sessionId).toBe(before.sessionId);
    expect(after.checkpoint.branchId).toBe(before.branchId);
    expect(after.checkpoint.message).toBe(message);
    expect(after.active.branchId).toBe(before.branchId);
    expect(after.active.snapshotId).toBe(after.checkpoint.snapshot.id);
    expect(after.active.resources.map(resource => resource.path).sort()).toEqual(
      before.resources.map(resource => resource.path).sort(),
    );

    await writeEvidence('m21_vscode_scm_checkpoint', {
      before,
      after,
      message,
    });
  });
});
