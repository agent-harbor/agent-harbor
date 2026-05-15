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
import { waitFor } from '../../helpers/scenario';

interface SnapshotMetadata {
  id: string;
  workspacePath: string;
}

interface AgentFsBranchInfo {
  id: string;
  workspacePath: string;
}

interface ManifestEntry {
  path: string;
  kind: string;
  hash: string;
  size: number;
}

interface AgentFsManifestResponse {
  entries: ManifestEntry[];
  manifestHash: string;
}

interface UriState {
  lastResult?: {
    route: { kind: string; branchId?: string };
    rootPath?: string;
    branchId?: string;
    importId?: string;
    mountPath?: string;
    sourceUrl?: string;
    lazyFetchEvidence?: { sourceBlobRequests?: number; verifiedBlobs?: unknown[] };
  };
  lastError?: string;
  lastImportStatus?: {
    state: string;
    label: string;
    importId?: string;
    mountPath?: string;
    sourceUrl?: string;
    error?: string;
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

async function createSourceWorkspace(): Promise<string> {
  const root = await fs.mkdtemp(path.join(os.tmpdir(), 'ah-vscode-m31-source-'));
  await fs.mkdir(path.join(root, 'imports'), { recursive: true });
  await fs.writeFile(
    path.join(root, 'imports', 'remote.txt'),
    'remote branch import ok\nsource=loopback\n',
  );
  await fs.writeFile(path.join(root, 'imports', 'offline.txt'), 'requires source daemon\n');
  return root;
}

async function createRemoteBranch(source: DaemonHarness): Promise<{
  branch: AgentFsBranchInfo;
  manifest: AgentFsManifestResponse;
  workspace: string;
}> {
  const workspace = await createSourceWorkspace();
  const snapshot = await fetchJson<SnapshotMetadata>(source.baseUrl, '/api/v1/snapshots', {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify({ workspacePath: workspace, name: 'm31-vscode-source' }),
  });
  const branch = await fetchJson<AgentFsBranchInfo>(source.baseUrl, '/api/v1/branches', {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify({ fromSnapshot: snapshot.id, name: 'm31-vscode-remote' }),
  });
  const manifest = await fetchJson<AgentFsManifestResponse>(
    source.baseUrl,
    `/api/v1/agentfs/branches/${encodeURIComponent(branch.id)}/manifest`,
  );
  return { branch, manifest, workspace };
}

async function openViaVSCodeUriHandler(agentHarborUri: string): Promise<void> {
  await browser.executeWorkbench(async (vscode, url) => {
    await vscode.commands.executeCommand('agentHarbor.uri.open', url);
  }, agentHarborUri);
}

async function uriState(): Promise<UriState> {
  return browser.executeWorkbench(async vscode => {
    return (await vscode.commands.executeCommand('agentHarbor.test.uri.state')) as UriState;
  });
}

async function currentWorkspaceRoot(): Promise<string | undefined> {
  return browser.executeWorkbench(async vscode => {
    return vscode.workspace.workspaceFolders?.[0]?.uri.fsPath;
  });
}

describe('Agent Harbor VS Code remote branch import URI', () => {
  let source: DaemonHarness | undefined;
  let sourceRoot: string | undefined;

  afterEach(async () => {
    await stopDaemonPid(source?.child.pid);
    if (sourceRoot) {
      await fs.rm(sourceRoot, { recursive: true, force: true });
    }
    source = undefined;
    sourceRoot = undefined;
  });

  it('e2e_vscode_remote_branch_import', async function () {
    this.timeout(120_000);
    sourceRoot = await fs.mkdtemp(path.join(os.tmpdir(), 'ah-vscode-m31-daemon-'));
    source = await startRealDaemon(sourceRoot);
    const remote = await createRemoteBranch(source);
    const url = `agent-harbor://fs/branch/${encodeURIComponent(remote.branch.id)}?host=${encodeURIComponent(source.baseUrl)}`;

    await openViaVSCodeUriHandler(url);
    const opened = await waitFor(
      async () => {
        const state = await uriState();
        const root = await currentWorkspaceRoot();
        return state.lastResult?.importId &&
          state.lastResult.mountPath &&
          root === state.lastResult.mountPath
          ? { state, root }
          : undefined;
      },
      30_000,
      'VS Code URI handler to import branch and open returned mount path',
    );

    const mountPath = opened.state.lastResult!.mountPath!;
    expect(opened.state.lastImportStatus?.state).toBe('ready');
    expect(opened.state.lastImportStatus?.label).toContain('branch');
    expect(opened.state.lastResult?.branchId).toBe(remote.branch.id);
    expect(path.isAbsolute(mountPath)).toBe(true);
    const entries = (await fs.readdir(path.join(mountPath, 'imports'))).sort();
    expect(entries).toEqual(['offline.txt', 'remote.txt']);

    const remoteEntry = remote.manifest.entries.find(entry => entry.path === 'imports/remote.txt');
    expect(remoteEntry?.kind).toBe('file');
    const remoteText = await fs.readFile(path.join(mountPath, 'imports', 'remote.txt'), 'utf8');
    expect(remoteText).toBe(
      await fs.readFile(path.join(remote.workspace, 'imports', 'remote.txt'), 'utf8'),
    );
    const status = await fetchJson<{
      import?: { sourceBlobRequests: number; verifiedBlobs: { hash: string }[] };
    }>(
      process.env['AH_VSCODE_E2E_BASE_URL']!,
      `/api/v1/agentfs/branches/${encodeURIComponent(remote.branch.id)}/status`,
    );
    expect(status.import?.sourceBlobRequests).toBeGreaterThanOrEqual(1);
    expect(status.import?.verifiedBlobs.some(blob => blob.hash === remoteEntry?.hash)).toBe(true);

    await stopDaemonPid(source.child.pid);
    source = undefined;
    await expect(openViaVSCodeUriHandler(url)).rejects.toThrow(/source manifest|fetch/i);
    const failed = await uriState();
    expect(failed.lastError).toMatch(/source manifest|fetch/i);
    expect(failed.lastImportStatus?.state).toBe('error');

    await writeEvidence('e2e_vscode_remote_branch_import', {
      url,
      branch: remote.branch,
      manifest: remote.manifest,
      mountPath,
      importedRead: remoteText,
      status,
      failedUriState: failed,
    });
  });
});
