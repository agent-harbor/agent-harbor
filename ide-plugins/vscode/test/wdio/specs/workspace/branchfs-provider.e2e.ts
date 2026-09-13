/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import fs from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';

import { browser, expect } from '@wdio/globals';

import { writeEvidence } from '../../helpers/artifacts';
import {
  createAgentHarborFsBranch,
  createSnapshot,
  daemonBaseUrl,
  waitFor,
  type AgentHarborFsBranchInfo,
  type SnapshotMetadata,
} from '../../helpers/scenario';
import { waitForStatusBarText } from '../../helpers/workbench';

interface AgentHarborFsBranchFile {
  text: string;
  branchId?: string;
  snapshotId?: string;
  path?: string;
}

interface AgentHarborFsBranchDiff {
  files: Array<{ path: string; status: string }>;
  filesChanged: number;
}

interface BranchFsMutationResponse {
  branchId: string;
  path: string;
  operation: string;
  previousHeadSnapshotId: string;
  headSnapshotId: string;
}

interface BranchFsWatchRegistration {
  token: string;
  uri: string;
  initialText: string;
  providerWatch: { uri: string; watched: true };
  providerWatchedUris: string[];
}

interface BranchFsWatchEvent {
  event: 'changed' | 'created' | 'deleted';
  uri: string;
  text?: string;
}

interface BranchFsWatchResult extends BranchFsWatchEvent {
  events: BranchFsWatchEvent[];
}

interface CreateShareResponse {
  tokenId: string;
  token: string;
  identifier: string;
  scope: string;
  url: string;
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

async function readBranchFile(
  branchId: string,
  filePath: string,
): Promise<AgentHarborFsBranchFile> {
  const response = await fetch(
    `${daemonBaseUrl()}/api/v1/branches/${encodeURIComponent(branchId)}/files/${filePath
      .split('/')
      .map(encodeURIComponent)
      .join('/')}`,
  );
  const text = await response.text();
  if (!response.ok) {
    throw new Error(`read branch file failed with HTTP ${response.status}: ${text}`);
  }
  const branchIdHeader = response.headers.get('x-ah-branch-id') ?? undefined;
  const snapshotIdHeader = response.headers.get('x-ah-snapshot-id') ?? undefined;
  const pathHeader = response.headers.get('x-ah-file-path') ?? undefined;
  return {
    text,
    ...(branchIdHeader !== undefined ? { branchId: branchIdHeader } : {}),
    ...(snapshotIdHeader !== undefined ? { snapshotId: snapshotIdHeader } : {}),
    ...(pathHeader !== undefined ? { path: pathHeader } : {}),
  };
}

async function writeBranchFile(
  branchId: string,
  filePath: string,
  text: string,
): Promise<BranchFsMutationResponse> {
  const response = await fetch(
    `${daemonBaseUrl()}/api/v1/branches/${encodeURIComponent(branchId)}/files/${filePath
      .split('/')
      .map(encodeURIComponent)
      .join('/')}`,
    {
      method: 'PUT',
      headers: { 'content-type': 'text/plain' },
      body: text,
    },
  );
  const body = await response.text();
  if (!response.ok) {
    throw new Error(`write branch file failed with HTTP ${response.status}: ${body}`);
  }
  return JSON.parse(body) as BranchFsMutationResponse;
}

async function createFixture(name: string): Promise<{
  root: string;
  base: SnapshotMetadata;
  branch: AgentHarborFsBranchInfo;
}> {
  const root = await fs.mkdtemp(
    path.join(process.env['AH_VSCODE_E2E_HARNESS_ROOT'] ?? os.tmpdir(), `${name}-`),
  );
  await fs.mkdir(path.join(root, 'src'), { recursive: true });
  await fs.writeFile(path.join(root, 'src', 'editable.txt'), 'base editable\n');
  await fs.writeFile(path.join(root, 'src', 'readonly.txt'), 'base readonly\n');
  const base = await createSnapshot({ workspacePath: root, name: `${name}-base` });
  const branch = await createAgentHarborFsBranch({ fromSnapshot: base.id, name });
  return { root, base, branch };
}

async function openEditAndSave(
  uri: string,
  text: string,
): Promise<{ uri: string; saved: boolean }> {
  return browser.executeWorkbench(
    async (vscode, targetUri, replacement) => {
      const document = await vscode.workspace.openTextDocument(vscode.Uri.parse(targetUri));
      const editor = await vscode.window.showTextDocument(document, { preview: false });
      const fullRange = new vscode.Range(
        document.positionAt(0),
        document.positionAt(document.getText().length),
      );
      const edited = await editor.edit((edit: { replace(range: unknown, value: string): void }) =>
        edit.replace(fullRange, replacement),
      );
      if (!edited) {
        throw new Error('failed to edit BranchFS document');
      }
      return { uri: document.uri.toString(), saved: await document.save() };
    },
    uri,
    text,
  );
}

async function readWorkspaceFile(uri: string): Promise<string> {
  return browser.executeWorkbench(async (vscode, targetUri) => {
    const bytes = await vscode.workspace.fs.readFile(vscode.Uri.parse(targetUri));
    return new TextDecoder().decode(bytes);
  }, uri);
}

async function openWorkspaceDocument(uri: string): Promise<string> {
  return browser.executeWorkbench(async (vscode, targetUri) => {
    const document = await vscode.workspace.openTextDocument(vscode.Uri.parse(targetUri));
    await vscode.window.showTextDocument(document, { preview: false });
    return document.getText();
  }, uri);
}

async function registerBranchFsWatcher(
  branchId: string,
  filePath: string,
  expectedText: string,
): Promise<BranchFsWatchRegistration> {
  return browser.executeWorkbench(
    async (vscode, id, watchedPath, expected) => {
      type WatchState = {
        watcher: { dispose(): void };
        subscriptions: Array<{ dispose(): void }>;
        timeout: ReturnType<typeof setTimeout>;
        promise: Promise<BranchFsWatchResult>;
        events: BranchFsWatchEvent[];
      };
      const stateRoot = globalThis as typeof globalThis & {
        __agentHarborBranchFsWatchE2e?: Map<string, WatchState>;
      };
      const states = stateRoot.__agentHarborBranchFsWatchE2e ?? new Map<string, WatchState>();
      stateRoot.__agentHarborBranchFsWatchE2e = states;

      const token = `watch-${Date.now()}-${Math.random().toString(16).slice(2)}`;
      const root = vscode.Uri.parse(`agentharborfs://branches/${encodeURIComponent(id)}/`);
      const target = vscode.Uri.joinPath(root, ...watchedPath.split('/').filter(Boolean));
      const initialText = new TextDecoder().decode(await vscode.workspace.fs.readFile(target));
      const watcher = vscode.workspace.createFileSystemWatcher(
        new vscode.RelativePattern(root, watchedPath),
        false,
        false,
        false,
      );
      const events: BranchFsWatchEvent[] = [];
      let resolveResult: (result: BranchFsWatchResult) => void = () => {};
      let rejectResult: (error: Error) => void = () => {};
      const promise = new Promise<BranchFsWatchResult>((resolve, reject) => {
        resolveResult = resolve;
        rejectResult = reject;
      });
      const timeout = setTimeout(() => {
        rejectResult(
          new Error(
            `BranchFS watcher did not observe ${target.toString()} changing to ${JSON.stringify(
              expected,
            )}; events=${JSON.stringify(events)}`,
          ),
        );
      }, 20_000);
      const record = (event: BranchFsWatchEvent['event'], eventUri: { toString(): string }) => {
        void (async () => {
          let text: string | undefined;
          try {
            text = new TextDecoder().decode(await vscode.workspace.fs.readFile(target));
          } catch {
            text = undefined;
          }
          const entry: BranchFsWatchEvent = {
            event,
            uri: eventUri.toString(),
            ...(text !== undefined ? { text } : {}),
          };
          events.push(entry);
          if (text === expected) {
            clearTimeout(timeout);
            resolveResult({ ...entry, events: [...events] });
          }
        })();
      };
      const subscriptions = [
        watcher.onDidChange((uri: { toString(): string }) => record('changed', uri)),
        watcher.onDidCreate((uri: { toString(): string }) => record('created', uri)),
        watcher.onDidDelete((uri: { toString(): string }) => record('deleted', uri)),
      ];
      const providerWatch = (await vscode.commands.executeCommand(
        'agentHarbor.test.agentharborfs.providerWatch',
        target.toString(),
      )) as { uri: string; watched: true };
      states.set(token, { watcher, subscriptions, timeout, promise, events });
      await new Promise(resolve => setTimeout(resolve, 100));
      const diagnostics = (await vscode.commands.executeCommand(
        'agentHarbor.test.agentharborfs.state',
      )) as { watchedUris?: string[] };
      return {
        token,
        uri: target.toString(),
        initialText,
        providerWatch,
        providerWatchedUris: diagnostics.watchedUris ?? [],
      };
    },
    branchId,
    filePath,
    expectedText,
  );
}

async function waitForBranchFsWatcher(token: string): Promise<BranchFsWatchResult> {
  return browser.executeWorkbench(async (_vscode, watchToken) => {
    type WatchState = {
      watcher: { dispose(): void };
      subscriptions: Array<{ dispose(): void }>;
      timeout: ReturnType<typeof setTimeout>;
      promise: Promise<BranchFsWatchResult>;
    };
    const states = (
      globalThis as typeof globalThis & {
        __agentHarborBranchFsWatchE2e?: Map<string, WatchState>;
      }
    ).__agentHarborBranchFsWatchE2e;
    const state = states?.get(watchToken);
    if (state === undefined) {
      throw new Error(`BranchFS watcher state was not registered: ${watchToken}`);
    }
    try {
      return await state.promise;
    } finally {
      clearTimeout(state.timeout);
      for (const subscription of state.subscriptions) {
        subscription.dispose();
      }
      state.watcher.dispose();
      states?.delete(watchToken);
    }
  }, token);
}

async function disposeBranchFsWatchers(): Promise<void> {
  await browser
    .executeWorkbench(async vscode => {
      type WatchState = {
        watcher: { dispose(): void };
        subscriptions: Array<{ dispose(): void }>;
        timeout: ReturnType<typeof setTimeout>;
      };
      const states = (
        globalThis as typeof globalThis & {
          __agentHarborBranchFsWatchE2e?: Map<string, WatchState>;
        }
      ).__agentHarborBranchFsWatchE2e;
      if (states === undefined) {
        return;
      }
      for (const state of states.values()) {
        clearTimeout(state.timeout);
        for (const subscription of state.subscriptions) {
          subscription.dispose();
        }
        state.watcher.dispose();
      }
      states.clear();
      await vscode.commands.executeCommand('agentHarbor.test.agentharborfs.clearProviderWatches');
    })
    .catch(() => {});
}

async function staleEditorSave(uri: string, staleText: string): Promise<Record<string, unknown>> {
  return browser.executeWorkbench(
    async (vscode, targetUri, replacement) => {
      const document = await vscode.workspace.openTextDocument(vscode.Uri.parse(targetUri));
      const editor = await vscode.window.showTextDocument(document, { preview: false });
      const fullRange = new vscode.Range(
        document.positionAt(0),
        document.positionAt(document.getText().length),
      );
      await editor.edit((edit: { replace(range: unknown, value: string): void }) =>
        edit.replace(fullRange, replacement),
      );
      try {
        return { saved: await document.save(), dirty: document.isDirty };
      } catch (error) {
        return {
          saved: false,
          dirty: document.isDirty,
          error: error instanceof Error ? `${error.name}: ${error.message}` : String(error),
        };
      }
    },
    uri,
    staleText,
  );
}

async function workspaceFsError(uri: string, op: 'write' | 'delete'): Promise<string> {
  return browser.executeWorkbench(
    async (vscode, targetUri, operation) => {
      try {
        if (operation === 'write') {
          await vscode.workspace.fs.writeFile(
            vscode.Uri.parse(targetUri),
            new TextEncoder().encode('forbidden\n'),
          );
        } else {
          await vscode.workspace.fs.delete(vscode.Uri.parse(targetUri));
        }
        return 'operation unexpectedly succeeded';
      } catch (error) {
        return error instanceof Error ? `${error.name}: ${error.message}` : String(error);
      }
    },
    uri,
    op,
  );
}

async function treeOperations(branchId: string): Promise<Record<string, unknown>> {
  return browser.executeWorkbench(async (vscode, id) => {
    const root = vscode.Uri.parse(`agentharborfs://branches/${encodeURIComponent(id)}/`);
    const dir = vscode.Uri.joinPath(root, 'tree');
    const file = vscode.Uri.joinPath(dir, 'created.txt');
    const renamed = vscode.Uri.joinPath(dir, 'renamed.txt');
    await vscode.workspace.fs.createDirectory(dir);
    await vscode.workspace.fs.writeFile(
      file,
      new TextEncoder().encode('created via workspace.fs\n'),
    );
    const afterWrite = new TextDecoder().decode(await vscode.workspace.fs.readFile(file));
    await vscode.workspace.fs.rename(file, renamed);
    const afterRename = new TextDecoder().decode(await vscode.workspace.fs.readFile(renamed));
    await vscode.workspace.fs.delete(renamed);
    let deleted = false;
    try {
      await vscode.workspace.fs.readFile(renamed);
    } catch {
      deleted = true;
    }
    return {
      afterWrite,
      afterRename,
      deleted,
      entries: (await vscode.workspace.fs.readDirectory(dir)).map(
        ([name, type]: [string, number]) => ({
          name,
          type,
        }),
      ),
    };
  }, branchId);
}

describe('Agent Harbor BranchFS VS Code provider', () => {
  let fixtureRoot: string | undefined;

  before(async () => {
    await waitForStatusBarText('AH ● connected', 10_000);
  });

  afterEach(async () => {
    if (fixtureRoot !== undefined) {
      await fs.rm(fixtureRoot, { recursive: true, force: true });
    }
    fixtureRoot = undefined;
    await disposeBranchFsWatchers();
    await browser.executeWorkbench(async vscode => {
      await vscode.commands.executeCommand('workbench.action.closeAllEditors');
    });
  });

  it('e2e_vscode_branchfs_provider_write_round_trip', async function () {
    this.timeout(60_000);
    const fixture = await createFixture('m50-branchfs-roundtrip');
    fixtureRoot = fixture.root;
    const uri = `agentharborfs://branches/${encodeURIComponent(fixture.branch.id)}/src/editable.txt`;
    const editedText = `saved through VS Code editor ${Date.now()}\n`;

    const saved = await openEditAndSave(uri, editedText);
    expect(saved.saved).toBe(true);
    const daemonFile = await waitFor(
      async () => {
        const file = await readBranchFile(fixture.branch.id, 'src/editable.txt');
        return file.text === editedText ? file : undefined;
      },
      10_000,
      'BranchFS editor save to reach daemon branch head',
    );
    const freshRead = await readWorkspaceFile(uri);
    const diff = await fetchJson<AgentHarborFsBranchDiff>(
      `/api/v1/branches/${encodeURIComponent(fixture.branch.id)}/diff`,
    );

    expect(freshRead).toBe(editedText);
    expect(daemonFile.text).toBe(editedText);
    expect(daemonFile.snapshotId).not.toBe(fixture.base.id);
    expect(diff.files.map(file => file.path)).toContain('src/editable.txt');

    await writeEvidence('e2e_vscode_branchfs_provider_write_round_trip', {
      branch: fixture.branch,
      saved,
      daemonFile,
      diff,
    });
  });

  it('e2e_vscode_branchfs_provider_external_watch_readback', async function () {
    this.timeout(90_000);
    const fixture = await createFixture('m50-branchfs-watch');
    fixtureRoot = fixture.root;
    const uri = `agentharborfs://branches/${encodeURIComponent(fixture.branch.id)}/src/editable.txt`;
    const externalText = `external watch mutation ${Date.now()}\n`;

    expect(await readWorkspaceFile(uri)).toBe('base editable\n');
    const watcher = await registerBranchFsWatcher(
      fixture.branch.id,
      'src/editable.txt',
      externalText,
    );
    expect(watcher.uri).toBe(uri);
    expect(watcher.initialText).toBe('base editable\n');
    expect(watcher.providerWatch).toEqual({ uri, watched: true });
    expect(watcher.providerWatchedUris.length).toBeGreaterThan(0);

    const mutation = await writeBranchFile(fixture.branch.id, 'src/editable.txt', externalText);
    const watchResult = await waitForBranchFsWatcher(watcher.token);
    const freshRead = await readWorkspaceFile(uri);

    expect(watchResult.uri).toBe(uri);
    expect(watchResult.text).toBe(externalText);
    expect(watchResult.events.some(event => event.text === externalText)).toBe(true);
    expect(freshRead).toBe(externalText);
    expect(mutation.headSnapshotId).not.toBe(fixture.base.id);

    await writeEvidence('e2e_vscode_branchfs_provider_external_watch_readback', {
      branch: fixture.branch,
      watcher,
      mutation,
      watchResult,
      freshRead,
    });
  });

  it('e2e_vscode_branchfs_tree_operations', async function () {
    this.timeout(60_000);
    const fixture = await createFixture('m50-branchfs-tree');
    fixtureRoot = fixture.root;

    const result = await treeOperations(fixture.branch.id);
    const diff = await fetchJson<AgentHarborFsBranchDiff>(
      `/api/v1/branches/${encodeURIComponent(fixture.branch.id)}/diff`,
    );

    expect(result.afterWrite).toBe('created via workspace.fs\n');
    expect(result.afterRename).toBe('created via workspace.fs\n');
    expect(result.deleted).toBe(true);
    expect(result.entries).toEqual([]);

    await writeEvidence('e2e_vscode_branchfs_tree_operations', {
      branch: fixture.branch,
      result,
      diff,
    });
  });

  it('e2e_vscode_branchfs_expected_head_conflict', async function () {
    this.timeout(60_000);
    const fixture = await createFixture('m50-branchfs-conflict');
    fixtureRoot = fixture.root;
    const uri = `agentharborfs://branches/${encodeURIComponent(fixture.branch.id)}/src/editable.txt`;
    const staleText = `stale editor save ${Date.now()}\n`;
    expect(await openWorkspaceDocument(uri)).toBe('base editable\n');
    const externalText = `external winning edit ${Date.now()}\n`;
    const mutation = await writeBranchFile(fixture.branch.id, 'src/editable.txt', externalText);
    const save = await staleEditorSave(uri, staleText);
    const daemonFile = await readBranchFile(fixture.branch.id, 'src/editable.txt');

    expect(save.saved).not.toBe(true);
    expect(JSON.stringify(save).toLowerCase()).toMatch(
      /conflict|stale|precondition|unavailable|false/,
    );
    expect(daemonFile.text).toBe(externalText);
    expect(daemonFile.text).not.toBe(staleText);

    await writeEvidence('e2e_vscode_branchfs_expected_head_conflict', {
      branch: fixture.branch,
      mutation,
      save,
      daemonFile,
    });
  });

  it('e2e_vscode_branchfs_readonly_guard', async function () {
    this.timeout(60_000);
    const fixture = await createFixture('m50-branchfs-readonly');
    fixtureRoot = fixture.root;
    const share = await fetchJson<CreateShareResponse>('/api/v1/agentharborfs/share', {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ identifier: fixture.branch.id, scope: 'branch', ttl: '5m' }),
    });

    const snapshotUri = `agentharborfs://snapshots/${encodeURIComponent(fixture.base.id)}/src/readonly.txt`;
    const baseUri = `agentharborfs://branch-bases/${encodeURIComponent(fixture.branch.id)}/src/readonly.txt`;
    const readonlyBranchUri = `agentharborfs://branches/${encodeURIComponent(
      fixture.branch.id,
    )}/src/readonly.txt?readonly=1`;
    const shareUri = `agentharborfs://shares/branch/${encodeURIComponent(
      fixture.branch.id,
    )}/src/readonly.txt?token=${encodeURIComponent(share.token)}`;

    expect(await readWorkspaceFile(snapshotUri)).toBe('base readonly\n');
    expect(await readWorkspaceFile(baseUri)).toBe('base readonly\n');
    expect(await readWorkspaceFile(readonlyBranchUri)).toBe('base readonly\n');
    expect(await readWorkspaceFile(shareUri)).toBe('base readonly\n');

    const errors = {
      snapshotWrite: await workspaceFsError(snapshotUri, 'write'),
      baseDelete: await workspaceFsError(baseUri, 'delete'),
      readonlyBranchWrite: await workspaceFsError(readonlyBranchUri, 'write'),
      shareWrite: await workspaceFsError(shareUri, 'write'),
    };

    for (const message of Object.values(errors)) {
      expect(message.toLowerCase()).toMatch(/permission|read-only/);
    }
    expect((await readBranchFile(fixture.branch.id, 'src/readonly.txt')).text).toBe(
      'base readonly\n',
    );

    await writeEvidence('e2e_vscode_branchfs_readonly_guard', {
      branch: fixture.branch,
      share: { tokenId: share.tokenId, identifier: share.identifier, scope: share.scope },
      errors,
    });
  });
});
