/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import fs from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';

import { browser, expect } from '@wdio/globals';

import { writeEvidence } from '../../helpers/artifacts';
import { startRealDaemon, stopDaemonPid, type DaemonHarness } from '../../helpers/daemon';
import { daemonBaseUrl, waitFor } from '../../helpers/scenario';
import { waitForStatusBarText } from '../../helpers/workbench';

interface SnapshotMetadata {
  id: string;
}

interface AgentHarborFsBranchInfo {
  id: string;
}

interface CreateImportResponse {
  importId: string;
  branchId: string;
  mountPath: string;
  sourceUrl: string;
}

interface AgentHarborFsBranchStatus {
  branchId: string;
  headSnapshotId: string;
  writable: boolean;
  mutationMode: string;
  import?: {
    sourceBranchId: string;
    sourceBlobRequests: number;
  };
}

async function fetchJson<T>(baseUrl: string, pathname: string, init?: RequestInit): Promise<T> {
  const response = await fetch(`${baseUrl}${pathname}`, init);
  const text = await response.text();
  if (!response.ok) {
    throw new Error(
      `${init?.method ?? 'GET'} ${pathname} failed with HTTP ${response.status}: ${text}`,
    );
  }
  return JSON.parse(text) as T;
}

async function readText(baseUrl: string, branchId: string, filePath: string): Promise<string> {
  const response = await fetch(
    `${baseUrl}/api/v1/branches/${encodeURIComponent(branchId)}/files/${filePath
      .split('/')
      .map(encodeURIComponent)
      .join('/')}`,
  );
  const text = await response.text();
  if (!response.ok) {
    throw new Error(`read ${filePath} failed with HTTP ${response.status}: ${text}`);
  }
  return text;
}

async function readBranchFsUri(branchId: string): Promise<string> {
  return browser.executeWorkbench(async (vscode, id) => {
    const bytes = await vscode.workspace.fs.readFile(
      vscode.Uri.parse(`agentharborfs://branches/${encodeURIComponent(id)}/imports/remote.txt`),
    );
    return new TextDecoder().decode(bytes);
  }, branchId);
}

async function createRemoteBranch(source: DaemonHarness): Promise<{
  root: string;
  branch: AgentHarborFsBranchInfo;
}> {
  const root = await fs.mkdtemp(path.join(os.tmpdir(), 'ah-vscode-m50-remote-source-'));
  await fs.mkdir(path.join(root, 'imports'), { recursive: true });
  await fs.writeFile(path.join(root, 'imports', 'remote.txt'), 'remote source remains read-only\n');
  const snapshot = await fetchJson<SnapshotMetadata>(source.baseUrl, '/api/v1/snapshots', {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify({ workspacePath: root, name: 'm50-remote-source' }),
  });
  const branch = await fetchJson<AgentHarborFsBranchInfo>(source.baseUrl, '/api/v1/branches', {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify({ fromSnapshot: snapshot.id, name: 'm50-remote-branchfs' }),
  });
  return { root, branch };
}

async function importRemoteBranch(
  source: DaemonHarness,
  branchId: string,
): Promise<CreateImportResponse> {
  const url = `agent-harbor://fs/branch/${encodeURIComponent(branchId)}?host=${encodeURIComponent(
    source.baseUrl,
  )}`;
  return fetchJson<CreateImportResponse>(daemonBaseUrl(), '/api/v1/agentharborfs/imports', {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify({ url }),
  });
}

async function writeImportedBranchUri(branchId: string): Promise<string> {
  return browser.executeWorkbench(async (vscode, id) => {
    const uri = vscode.Uri.parse(
      `agentharborfs://branches/${encodeURIComponent(id)}/imports/remote.txt`,
    );
    const document = await vscode.workspace.openTextDocument(uri);
    const editor = await vscode.window.showTextDocument(document, { preview: false });
    const fullRange = new vscode.Range(
      document.positionAt(0),
      document.positionAt(document.getText().length),
    );
    await editor.edit((edit: { replace(range: unknown, value: string): void }) =>
      edit.replace(fullRange, 'attempted imported write\n'),
    );
    try {
      const saved = await document.save();
      return saved ? 'save unexpectedly succeeded' : 'save rejected';
    } catch (error) {
      return error instanceof Error ? `${error.name}: ${error.message}` : String(error);
    }
  }, branchId);
}

describe('Agent Harbor VS Code imported BranchFS write semantics', () => {
  let source: DaemonHarness | undefined;
  let sourceRoot: string | undefined;
  let branchRoot: string | undefined;

  before(async () => {
    await waitForStatusBarText('AH ● connected', 10_000);
  });

  afterEach(async () => {
    await stopDaemonPid(source?.child.pid);
    if (sourceRoot !== undefined) {
      await fs.rm(sourceRoot, { recursive: true, force: true });
    }
    if (branchRoot !== undefined) {
      await fs.rm(branchRoot, { recursive: true, force: true });
    }
    source = undefined;
    sourceRoot = undefined;
    branchRoot = undefined;
    await browser.executeWorkbench(async vscode => {
      await vscode.commands.executeCommand('workbench.action.closeAllEditors');
    });
  });

  it('e2e_vscode_remote_branchfs_write', async function () {
    this.timeout(120_000);
    sourceRoot = await fs.mkdtemp(path.join(os.tmpdir(), 'ah-vscode-m50-remote-daemon-'));
    source = await startRealDaemon(sourceRoot);
    const remote = await createRemoteBranch(source);
    branchRoot = remote.root;
    const imported = await importRemoteBranch(source, remote.branch.id);

    const importedRead = await waitFor(
      async () => {
        const text = await readBranchFsUri(imported.branchId);
        return text.includes('remote source') ? text : undefined;
      },
      20_000,
      'imported BranchFS file to read through VS Code BranchFS provider',
    );
    const status = await fetchJson<AgentHarborFsBranchStatus>(
      daemonBaseUrl(),
      `/api/v1/agentharborfs/branches/${encodeURIComponent(imported.branchId)}/status`,
    );
    const writeError = await writeImportedBranchUri(imported.branchId);
    const sourceAfter = await readText(source.baseUrl, remote.branch.id, 'imports/remote.txt');
    const localAfter = await readBranchFsUri(imported.branchId);

    expect(status.writable).toBe(false);
    expect(status.mutationMode).toBe('read-only-import');
    expect(writeError.toLowerCase()).toMatch(/permission|read-only|forbidden|rejected/);
    expect(sourceAfter).toBe('remote source remains read-only\n');
    expect(localAfter).toBe(importedRead);

    await writeEvidence('e2e_vscode_remote_branchfs_write', {
      remote,
      imported,
      status,
      writeError,
      sourceAfter,
      localAfter,
    });
  });
});
