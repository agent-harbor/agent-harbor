/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import fs from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { execFile as execFileCallback } from 'node:child_process';
import { promisify } from 'node:util';

import { browser, expect } from '@wdio/globals';

import { writeEvidence } from '../../helpers/artifacts';
import { startRealDaemon, stopDaemonPid, type DaemonHarness } from '../../helpers/daemon';
import { waitFor } from '../../helpers/scenario';

const execFile = promisify(execFileCallback);
const DIRTY_REMOTE_TEXT = 'remote branch import ok\nsource=full-ahr\nworking-tree=dirty\n';

interface SnapshotMetadata {
  id: string;
  workspacePath: string;
}

interface AgentHarborFsBranchInfo {
  id: string;
  workspacePath: string;
}

interface ManifestEntry {
  path: string;
  kind: string;
  hash: string;
  size: number;
}

interface AgentHarborFsManifestResponse {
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
  const root = await fs.mkdtemp(path.join(os.tmpdir(), 'ah-vscode-m55-source-'));
  await fs.mkdir(path.join(root, 'imports'), { recursive: true });
  await fs.writeFile(path.join(root, 'imports', 'remote.txt'), 'committed remote import base\n');
  await fs.writeFile(path.join(root, 'imports', 'offline.txt'), 'offline full-ahr carried file\n');
  await git(root, ['init', '-b', 'main']).catch(async () => {
    await git(root, ['init']);
    await git(root, ['checkout', '-b', 'main']);
  });
  await git(root, ['config', 'user.name', 'Agent Harbor']);
  await git(root, ['config', 'user.email', 'agent-harbor@example.test']);
  await git(root, ['add', 'imports/remote.txt', 'imports/offline.txt']);
  await git(root, ['commit', '-m', 'base import history']);
  await fs.writeFile(path.join(root, 'imports', 'remote.txt'), DIRTY_REMOTE_TEXT);
  await fs.writeFile(path.join(root, 'notes.md'), 'untracked editor context\n');
  return root;
}

async function git(cwd: string, args: string[]): Promise<string> {
  const { stdout } = await execFile('git', ['-C', cwd, ...args]);
  return stdout;
}

async function gitCapture(cwd: string, args: string[]): Promise<string> {
  const home = await fs.mkdtemp(path.join(os.tmpdir(), 'ah-vscode-m55-git-home-'));
  try {
    const { stdout } = await execFile('git', ['-c', `safe.directory=${cwd}`, '-C', cwd, ...args], {
      env: {
        ...process.env,
        GIT_OPTIONAL_LOCKS: '0',
        GIT_CONFIG_NOSYSTEM: '1',
        GIT_CONFIG_GLOBAL: path.join(home, 'gitconfig'),
        HOME: home,
      },
    });
    return stdout;
  } finally {
    await fs.rm(home, { recursive: true, force: true });
  }
}

async function createRemoteBranch(source: DaemonHarness): Promise<{
  branch: AgentHarborFsBranchInfo;
  manifest: AgentHarborFsManifestResponse;
  workspace: string;
}> {
  const workspace = await createSourceWorkspace();
  const snapshot = await fetchJson<SnapshotMetadata>(source.baseUrl, '/api/v1/snapshots', {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify({ workspacePath: workspace, name: 'm55-vscode-source' }),
  });
  const branch = await fetchJson<AgentHarborFsBranchInfo>(source.baseUrl, '/api/v1/branches', {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify({ fromSnapshot: snapshot.id, name: 'm55-vscode-remote' }),
  });
  const manifest = await fetchJson<AgentHarborFsManifestResponse>(
    source.baseUrl,
    `/api/v1/agentharborfs/branches/${encodeURIComponent(branch.id)}/manifest`,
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
    sourceRoot = await fs.mkdtemp(path.join(os.tmpdir(), 'ah-vscode-m55-daemon-'));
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
    expect(await fs.readFile(path.join(mountPath, '.git', 'HEAD'), 'utf8')).toContain('main');
    const remoteText = await fs.readFile(path.join(mountPath, 'imports', 'remote.txt'), 'utf8');
    expect(remoteText).toBe(DIRTY_REMOTE_TEXT);
    const logOutput = await gitCapture(mountPath, ['log', '--oneline', '--', 'imports/remote.txt']);
    expect(logOutput).toContain('base import history');
    const gitStatus = await gitCapture(mountPath, [
      'status',
      '--porcelain=v1',
      '--untracked-files=all',
    ]);
    expect(gitStatus.split('\n')).toContain(' M imports/remote.txt');
    expect(gitStatus.split('\n')).toContain('?? notes.md');

    await stopDaemonPid(source.child.pid);
    source = undefined;
    expect(await fs.readFile(path.join(mountPath, 'imports', 'offline.txt'), 'utf8')).toBe(
      'offline full-ahr carried file\n',
    );
    expect(await fs.readFile(path.join(mountPath, 'imports', 'remote.txt'), 'utf8')).toBe(
      DIRTY_REMOTE_TEXT,
    );
    const status = await fetchJson<{
      materialization?: { state?: string };
      fetch?: { state?: string; blobsFetched?: number; blobsTotal?: number };
      import?: {
        sourceBlobRequests: number;
        localBlobHits: number;
        snapshotIndexEntries: number;
        snapshotIndexBlobReads: number;
        errors?: unknown[];
      };
    }>(
      process.env['AH_VSCODE_E2E_BASE_URL']!,
      `/api/v1/agentharborfs/branches/${encodeURIComponent(remote.branch.id)}/status`,
    );
    expect(remoteEntry?.kind).toBe('file');
    expect(status.materialization?.state).toBe('complete');
    expect(status.fetch?.state).toBe('complete');
    expect(status.fetch?.blobsFetched).toBe(status.fetch?.blobsTotal);
    expect(status.import?.sourceBlobRequests).toBe(0);
    expect(status.import?.localBlobHits).toBeGreaterThan(0);
    expect(status.import?.snapshotIndexEntries).toBeGreaterThan(0);
    expect(status.import?.snapshotIndexBlobReads).toBe(status.import?.snapshotIndexEntries);
    expect(status.import?.errors ?? []).toEqual([]);

    await writeEvidence('e2e_vscode_remote_branch_import', {
      url,
      branch: remote.branch,
      manifest: remote.manifest,
      mountPath,
      importedRead: remoteText,
      gitLog: logOutput,
      gitStatus,
      status,
    });
  });
});
