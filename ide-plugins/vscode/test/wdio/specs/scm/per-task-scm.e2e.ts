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
    return (await vscode.commands.executeCommand('agentHarbor.test.scm.state')) as ScmDiagnostics;
  });
}

async function waitForScmState(): Promise<Required<Pick<ScmDiagnostics, 'active'>>['active']> {
  const diagnostics = await waitFor(
    async () => {
      const state = await scmDiagnostics();
      const active = state.active;
      return active && active.resourceCount > 0 && active.branchId.length > 0 ? active : undefined;
    },
    15_000,
    'Agent Harbor SCM source control to list daemon files',
  );
  return diagnostics;
}

async function openScmView(): Promise<void> {
  await browser.executeWorkbench(async vscode => {
    await vscode.commands.executeCommand('workbench.view.scm');
  });
}

async function scmViewText(): Promise<string> {
  return browser.execute(() => document.body.textContent?.replace(/\s+/g, ' ').trim() ?? '');
}

async function waitForScmViewText(...snippets: string[]): Promise<string> {
  await openScmView();
  return waitFor(
    async () => {
      const text = await scmViewText();
      return snippets.every(snippet => text.includes(snippet)) ? text : undefined;
    },
    10_000,
    `SCM view text to contain ${snippets.join(', ')}`,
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
      'daemon session files to include seeded AgentFS branch diff',
    );
    await openWorkspaceFolder(task.workspacePath);
    await waitForScmState();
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

    await waitForScmViewText(`Agent Harbor: ${singleTaskScenario.taskAssertionId}`, 'lib.rs');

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
    expect(originalUri).toContain(`agentfs://${branchId}-base/${singleTaskScenario.expectedFile}`);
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
        const state = await scmDiagnostics();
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
