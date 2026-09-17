/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import {
  ApiClientError,
  type AgentHarborFsBranchDiffResponse,
  type AgentHarborFsManifestEntry,
} from '@agent-harbor/rest-client';
import * as vscode from 'vscode';

import { createDaemonClient, type AgentHarborDaemonClient } from './daemon-client.js';
import type { AgentHarborExtensionApi } from './extension.js';

const SCHEME = 'agentharborfs';
const OPEN_PREVIEW_COMMAND = 'agentHarbor.agentharborfs.openPreview';
const TEST_STATE_COMMAND = 'agentHarbor.test.agentharborfs.state';
const TEST_OPEN_COMMAND = 'agentHarbor.test.agentharborfs.open';
const TEST_PROVIDER_WATCH_COMMAND = 'agentHarbor.test.agentharborfs.providerWatch';
const TEST_CLEAR_PROVIDER_WATCHES_COMMAND = 'agentHarbor.test.agentharborfs.clearProviderWatches';
const WATCH_POLL_INTERVAL_MS = 1000;

type AgentHarborFsResourceKind = 'root' | 'branch' | 'snapshot' | 'branch-base' | 'share';

export interface ParsedAgentHarborFsUri {
  kind: AgentHarborFsResourceKind;
  branchId: string;
  path: string;
  readOnly: boolean;
  sessionId?: string;
  snapshotId?: string;
  share?: {
    token: string;
    sourceKind: 'branch' | 'snapshot';
    sourceId: string;
  };
}

export interface AgentHarborFsPreviewDiagnostics {
  active?: {
    uri: string;
    branchId: string;
    path: string;
    readOnly: boolean;
    warning?: string;
  };
  lastOpen?: {
    requestedUri: string;
    status: 'requested' | 'opened' | 'failed';
    openedUri?: string;
    error?: string;
  };
  lastMutation?: {
    uri: string;
    operation: string;
    branchId: string;
    path: string;
    destinationPath?: string;
    previousHeadSnapshotId: string;
    headSnapshotId: string;
    headContentId: string;
  };
  lastError?: string;
  watchedUris?: string[];
}

interface ManifestPage {
  sourceKind: string;
  sourceId: string;
  snapshotId: string;
  algorithm: string;
  manifestHash: string;
  entries: AgentHarborFsManifestEntry[];
  totalEntries: number;
  nextCursor?: string;
}

function serializeError(error: unknown): string {
  if (error instanceof Error) {
    return error.message;
  }
  return String(error);
}

function encodePathSegments(value: string): string {
  return value
    .split('/')
    .filter(segment => segment.length > 0)
    .map(encodeURIComponent)
    .join('/');
}

function decodePathSegments(value: string): string {
  return value
    .split('/')
    .filter(segment => segment.length > 0)
    .map(decodeURIComponent)
    .join('/');
}

function previewWarning(uri: vscode.Uri, parsed: ParsedAgentHarborFsUri): string {
  const label =
    parsed.kind === 'branch' ? parsed.branchId : `${parsed.kind}:${parsed.branchId || uri.path}`;
  return `AgentHarborFS preview is read-only: ${label}/${parsed.path || uri.path}`;
}

function directoryStat(mtime = 0): vscode.FileStat {
  return { type: vscode.FileType.Directory, ctime: 0, mtime, size: 0 };
}

function pathContainsDirectory(parent: string, child: string): boolean {
  if (parent.length === 0) {
    return child.length > 0;
  }
  return child.startsWith(`${parent}/`) && child.length > parent.length + 1;
}

function childEntry(
  directoryPath: string,
  filePath: string,
  kind: vscode.FileType,
): { name: string; type: vscode.FileType } | undefined {
  if (!pathContainsDirectory(directoryPath, filePath)) {
    return undefined;
  }

  const relativePath =
    directoryPath.length === 0 ? filePath : filePath.slice(directoryPath.length + 1);
  const [name, ...rest] = relativePath.split('/');
  if (name === undefined || name.length === 0) {
    return undefined;
  }

  return {
    name,
    type: rest.length > 0 ? vscode.FileType.Directory : kind,
  };
}

function manifestEntryType(entry: AgentHarborFsManifestEntry): vscode.FileType {
  switch (entry.kind) {
    case 'directory':
      return vscode.FileType.Directory;
    case 'symlink':
      return vscode.FileType.SymbolicLink;
    default:
      return vscode.FileType.File;
  }
}

function manifestEntryMtime(entry: AgentHarborFsManifestEntry): number {
  return entry.mtimeNanos === undefined ? 0 : Math.floor(Number(entry.mtimeNanos) / 1_000_000);
}

function readonlyError(parsed: ParsedAgentHarborFsUri): vscode.FileSystemError {
  if (parsed.kind === 'branch' && parsed.readOnly) {
    return vscode.FileSystemError.NoPermissions('AgentHarborFS branch preview is read-only');
  }
  if (parsed.kind === 'share') {
    return vscode.FileSystemError.NoPermissions('AgentHarborFS share is read-only in this client');
  }
  return vscode.FileSystemError.NoPermissions(
    `AgentHarborFS ${parsed.kind} resources are read-only; mutate agentharborfs://branches/<id>/ paths instead`,
  );
}

function staleWriteError(error: ApiClientError): vscode.FileSystemError {
  const details = error.apiError?.errors;
  const current = details?.['currentHead']?.[0];
  const expected = details?.['expectedHead']?.[0];
  const suffix =
    current && expected
      ? ` Current head is ${current}; the editor saved against ${expected}. Reload the remote document and reapply your edit.`
      : ' Reload the remote document and reapply your edit.';
  return vscode.FileSystemError.Unavailable(`BranchFS stale write conflict.${suffix}`);
}

class AgentHarborFsFileSystemProvider implements vscode.FileSystemProvider {
  private readonly emitter = new vscode.EventEmitter<vscode.FileChangeEvent[]>();
  readonly onDidChangeFile = this.emitter.event;

  constructor(private readonly owner: AgentHarborFsController) {}

  watch(uri: vscode.Uri): vscode.Disposable {
    return this.owner.watch(uri);
  }

  async stat(uri: vscode.Uri): Promise<vscode.FileStat> {
    return this.owner.stat(uri);
  }

  async readDirectory(uri: vscode.Uri): Promise<[string, vscode.FileType][]> {
    return this.owner.readDirectory(uri);
  }

  async readFile(uri: vscode.Uri): Promise<Uint8Array> {
    return this.owner.readFile(uri);
  }

  async createDirectory(uri: vscode.Uri): Promise<void> {
    await this.owner.createDirectory(uri);
  }

  async writeFile(
    uri: vscode.Uri,
    content: Uint8Array,
    options: { create: boolean; overwrite: boolean },
  ): Promise<void> {
    await this.owner.writeFile(uri, content, options);
  }

  async delete(uri: vscode.Uri, options: { recursive: boolean }): Promise<void> {
    await this.owner.delete(uri, options);
  }

  async rename(oldUri: vscode.Uri, newUri: vscode.Uri, options: { overwrite: boolean }) {
    await this.owner.rename(oldUri, newUri, options);
  }

  fire(events: vscode.FileChangeEvent[]): void {
    this.emitter.fire(events);
  }
}

class AgentHarborFsPreviewCodeLensProvider implements vscode.CodeLensProvider {
  constructor(private readonly owner: AgentHarborFsController) {}

  provideCodeLenses(document: vscode.TextDocument): vscode.CodeLens[] {
    if (document.uri.scheme !== SCHEME) {
      return [];
    }
    const parsed = this.owner.parseUri(document.uri);
    if (!this.owner.isReadOnly(parsed)) {
      return [];
    }
    const title = previewWarning(document.uri, parsed);
    return [
      new vscode.CodeLens(new vscode.Range(0, 0, 0, 0), {
        title,
        command: '',
      }),
    ];
  }
}

export class AgentHarborFsController implements vscode.Disposable {
  private readonly disposables: vscode.Disposable[] = [];
  private readonly watchedUris = new Set<string>();
  private readonly watchRefCounts = new Map<string, number>();
  private readonly testProviderWatchDisposables = new Map<string, vscode.Disposable>();
  private readonly branchHeadById = new Map<string, string>();
  private readonly fileHeadByUri = new Map<string, string>();
  private provider: AgentHarborFsFileSystemProvider | undefined;
  private watchPollTimer: NodeJS.Timeout | undefined;
  private watchPollInFlight = false;
  private lastActive: AgentHarborFsPreviewDiagnostics['active'];
  private lastOpen: AgentHarborFsPreviewDiagnostics['lastOpen'];
  private lastMutation: AgentHarborFsPreviewDiagnostics['lastMutation'];
  private lastError: string | undefined;

  constructor(
    private readonly output: vscode.OutputChannel,
    private readonly daemonApi: Pick<
      AgentHarborExtensionApi,
      'getDiagnostics' | 'refreshDaemonStatus'
    >,
  ) {}

  start(): void {
    const provider = new AgentHarborFsFileSystemProvider(this);
    const codeLensProvider = new AgentHarborFsPreviewCodeLensProvider(this);
    this.provider = provider;
    this.disposables.push(
      vscode.workspace.registerFileSystemProvider(SCHEME, provider, {
        isCaseSensitive: true,
      }),
      vscode.languages.registerCodeLensProvider({ scheme: SCHEME }, codeLensProvider),
      vscode.window.onDidChangeActiveTextEditor(editor => this.recordActiveEditor(editor)),
      vscode.commands.registerCommand(OPEN_PREVIEW_COMMAND, (uri: string) => this.openPreview(uri)),
      vscode.commands.registerCommand(TEST_STATE_COMMAND, () => this.diagnostics()),
      vscode.commands.registerCommand(TEST_OPEN_COMMAND, (uri: string) => this.openPreview(uri)),
      vscode.commands.registerCommand(TEST_PROVIDER_WATCH_COMMAND, (uri: string) =>
        this.startTestProviderWatch(uri),
      ),
      vscode.commands.registerCommand(TEST_CLEAR_PROVIDER_WATCHES_COMMAND, () =>
        this.clearTestProviderWatches(),
      ),
    );
    this.recordActiveEditor(vscode.window.activeTextEditor);
    this.watchPollTimer = setInterval(
      () => void this.pollWatchedBranches(),
      WATCH_POLL_INTERVAL_MS,
    );
  }

  dispose(): void {
    if (this.watchPollTimer !== undefined) {
      clearInterval(this.watchPollTimer);
      this.watchPollTimer = undefined;
    }
    this.clearTestProviderWatches();
    this.watchRefCounts.clear();
    this.watchedUris.clear();
    for (const disposable of this.disposables.splice(0)) {
      disposable.dispose();
    }
    this.provider = undefined;
  }

  diagnostics(): AgentHarborFsPreviewDiagnostics {
    return {
      ...(this.lastActive !== undefined ? { active: this.lastActive } : {}),
      ...(this.lastOpen !== undefined ? { lastOpen: this.lastOpen } : {}),
      ...(this.lastMutation !== undefined ? { lastMutation: this.lastMutation } : {}),
      ...(this.lastError !== undefined ? { lastError: this.lastError } : {}),
      watchedUris: [...this.watchedUris],
    };
  }

  parseUri(uri: vscode.Uri): ParsedAgentHarborFsUri {
    const query = new URLSearchParams(uri.query);
    const sessionId = query.get('sessionId') ?? undefined;
    const snapshotId = query.get('snapshotId') ?? undefined;
    const queryPath = query.get('path') ?? undefined;
    const readonly = query.get('readonly') === '1' || query.get('readonly') === 'true';
    const authority = decodeURIComponent(uri.authority);
    const pathSegments = decodePathSegments(uri.path).split('/').filter(Boolean);

    if (authority === 'branches') {
      const [branchId, ...rest] = pathSegments;
      return {
        kind: branchId ? 'branch' : 'root',
        branchId: branchId ?? '',
        path: queryPath ?? rest.join('/'),
        readOnly: readonly,
        ...(sessionId !== undefined ? { sessionId } : {}),
        ...(snapshotId !== undefined ? { snapshotId } : {}),
      };
    }

    if (authority === 'snapshots') {
      const [id, ...rest] = pathSegments;
      return {
        kind: id ? 'snapshot' : 'root',
        branchId: id ?? '',
        path: queryPath ?? rest.join('/'),
        readOnly: true,
        ...(sessionId !== undefined ? { sessionId } : {}),
        ...(snapshotId !== undefined ? { snapshotId } : {}),
      };
    }

    if (authority === 'branch-bases') {
      const [branchId, ...rest] = pathSegments;
      return {
        kind: branchId ? 'branch-base' : 'root',
        branchId: branchId ?? '',
        path: queryPath ?? rest.join('/'),
        readOnly: true,
        ...(sessionId !== undefined ? { sessionId } : {}),
        ...(snapshotId !== undefined ? { snapshotId } : {}),
      };
    }

    if (authority === 'shares') {
      const [first, second, third, ...rest] = pathSegments;
      const queryToken = query.get('token') ?? undefined;
      if (queryToken !== undefined && (first === 'branch' || first === 'snapshot') && second) {
        return {
          kind: 'share',
          branchId: second,
          path: queryPath ?? [third, ...rest].filter(Boolean).join('/'),
          readOnly: true,
          share: { token: queryToken, sourceKind: first, sourceId: second },
        };
      }
      if (second === 'branch' || second === 'snapshot') {
        return {
          kind: 'share',
          branchId: third ?? '',
          path: queryPath ?? rest.join('/'),
          readOnly: true,
          ...(first !== undefined && third !== undefined
            ? { share: { token: first, sourceKind: second, sourceId: third } }
            : {}),
        };
      }
      return { kind: 'root', branchId: '', path: '', readOnly: true };
    }

    if (authority.length === 0) {
      const [branchId, ...rest] = pathSegments;
      if (branchId !== undefined && branchId.length > 0) {
        return {
          kind: 'branch',
          branchId,
          path: queryPath ?? rest.join('/'),
          readOnly: readonly,
          ...(sessionId !== undefined ? { sessionId } : {}),
          ...(snapshotId !== undefined ? { snapshotId } : {}),
        };
      }
      return { kind: 'root', branchId: '', path: '', readOnly: true };
    }

    if (authority.endsWith('-base')) {
      return {
        kind: 'branch-base',
        branchId: authority.slice(0, -'-base'.length),
        path: queryPath ?? decodePathSegments(uri.path),
        readOnly: true,
        ...(sessionId !== undefined ? { sessionId } : {}),
        ...(snapshotId !== undefined ? { snapshotId } : {}),
      };
    }

    return {
      kind: 'branch',
      branchId: authority,
      path: queryPath ?? decodePathSegments(uri.path),
      readOnly: readonly,
      ...(sessionId !== undefined ? { sessionId } : {}),
      ...(snapshotId !== undefined ? { snapshotId } : {}),
    };
  }

  isReadOnly(parsed: ParsedAgentHarborFsUri): boolean {
    return (
      parsed.readOnly ||
      parsed.kind === 'snapshot' ||
      parsed.kind === 'branch-base' ||
      parsed.kind === 'share'
    );
  }

  normalizePreviewUri(uri: vscode.Uri): vscode.Uri {
    const parsed = this.parseUri(uri);
    if (parsed.kind !== 'branch' || parsed.branchId.length === 0) {
      return uri;
    }
    return this.branchUri(parsed.branchId, parsed.path, true);
  }

  watch(uri: vscode.Uri): vscode.Disposable {
    const key = uri.toString();
    this.addWatchedUri(key);
    return new vscode.Disposable(() => {
      this.removeWatchedUri(key);
    });
  }

  async stat(uri: vscode.Uri): Promise<vscode.FileStat> {
    const parsed = this.parseUri(uri);
    if (parsed.path.length === 0) {
      if (parsed.kind === 'branch') {
        const branch = await this.resolveBranch(parsed.branchId);
        this.branchHeadById.set(branch.id, branch.headSnapshot.id);
      }
      return directoryStat();
    }

    const entry = await this.findManifestEntry(parsed);
    if (entry === undefined) {
      throw vscode.FileSystemError.FileNotFound(uri);
    }
    const type = manifestEntryType(entry);
    return {
      type,
      ctime: 0,
      mtime: manifestEntryMtime(entry),
      size: Number(entry.size),
    };
  }

  async readDirectory(uri: vscode.Uri): Promise<[string, vscode.FileType][]> {
    const parsed = this.parseUri(uri);
    if (parsed.kind === 'root' && parsed.branchId.length === 0 && parsed.path.length === 0) {
      return this.readRootDirectory(uri);
    }

    const manifest = await this.manifestForParsed(parsed);
    const entries = new Map<string, vscode.FileType>();
    let exactDirectory = parsed.path.length === 0;

    for (const entry of manifest.entries) {
      if (entry.path === parsed.path && manifestEntryType(entry) === vscode.FileType.Directory) {
        exactDirectory = true;
        continue;
      }
      const child = childEntry(parsed.path, entry.path, manifestEntryType(entry));
      if (child === undefined) {
        continue;
      }
      const existing = entries.get(child.name);
      if (existing === vscode.FileType.Directory) {
        continue;
      }
      entries.set(child.name, child.type);
    }

    if (!exactDirectory && entries.size === 0) {
      const file = manifest.entries.find(entry => entry.path === parsed.path);
      if (file !== undefined) {
        throw vscode.FileSystemError.FileNotADirectory(uri);
      }
      throw vscode.FileSystemError.FileNotFound(uri);
    }

    return Array.from(entries.entries()).sort(([left], [right]) => left.localeCompare(right));
  }

  async readRootDirectory(uri: vscode.Uri): Promise<[string, vscode.FileType][]> {
    const parsed = this.parseUri(uri);
    try {
      const client = await this.daemonClient();
      if (uri.authority === 'snapshots') {
        const snapshots = await client.rest.listSnapshots({});
        return snapshots.snapshots
          .map(
            snapshot =>
              [snapshot.id, vscode.FileType.Directory] satisfies [string, vscode.FileType],
          )
          .sort(([left], [right]) => left.localeCompare(right));
      }
      const branches = await client.rest.listAgentHarborFsBranches({});
      return branches.branches
        .map(branch => [branch.id, vscode.FileType.Directory] satisfies [string, vscode.FileType])
        .sort(([left], [right]) => left.localeCompare(right));
    } catch (error) {
      this.recordFileSystemError('directory read', error);
      if (parsed.kind === 'root') {
        throw error;
      }
      throw this.mapFileSystemError(error, uri);
    }
  }

  async readFile(uri: vscode.Uri): Promise<Uint8Array> {
    const parsed = this.parseUri(uri);
    if (parsed.path.length === 0) {
      throw vscode.FileSystemError.FileIsADirectory(uri);
    }

    try {
      const client = await this.daemonClient();
      if (parsed.sessionId !== undefined && parsed.snapshotId !== undefined) {
        const document = await client.rest.readSessionFile(parsed.sessionId, parsed.path, {
          snapshotId: parsed.snapshotId,
        });
        return new Uint8Array(await document.blob.arrayBuffer());
      }

      if (parsed.kind === 'branch' && !parsed.readOnly) {
        const branchId = await this.branchIdForAgentHarborFsAccess(client, parsed.branchId);
        const status = await client.rest.getAgentHarborFsBranchStatus(branchId);
        if (!status.writable) {
          const entry = await this.findManifestEntry({ ...parsed, branchId });
          if (entry === undefined) {
            throw vscode.FileSystemError.FileNotFound(uri);
          }
          if (manifestEntryType(entry) === vscode.FileType.Directory) {
            throw vscode.FileSystemError.FileIsADirectory(uri);
          }
          if (status.import !== undefined) {
            await client.rest.prefetchAgentHarborFsBranch(branchId, {
              prefixes: [entry.path],
              limit: 1,
            });
          }
          const blob = await this.readManifestBlob(client, { ...parsed, branchId }, entry);
          this.branchHeadById.set(branchId, status.headSnapshotId);
          this.fileHeadByUri.set(uri.toString(), status.headSnapshotId);
          return new Uint8Array(await blob.arrayBuffer());
        }
        const document = await client.rest.readAgentHarborFsBranchFile(branchId, parsed.path);
        const snapshotId = document.snapshotId ?? status.headSnapshotId;
        this.branchHeadById.set(branchId, snapshotId);
        this.fileHeadByUri.set(uri.toString(), snapshotId);
        return new Uint8Array(await document.blob.arrayBuffer());
      }

      const entry = await this.findManifestEntry(parsed);
      if (entry === undefined) {
        throw vscode.FileSystemError.FileNotFound(uri);
      }
      if (manifestEntryType(entry) === vscode.FileType.Directory) {
        throw vscode.FileSystemError.FileIsADirectory(uri);
      }
      const blob = await this.readManifestBlob(client, parsed, entry);
      return new Uint8Array(await blob.arrayBuffer());
    } catch (error) {
      this.lastError = serializeError(error);
      this.output.appendLine(`Agent Harbor agentharborfs read failed: ${this.lastError}`);
      throw this.mapFileSystemError(error, uri);
    }
  }

  async createDirectory(uri: vscode.Uri): Promise<void> {
    const parsed = await this.mutableBranch(uri);
    try {
      const client = await this.daemonClient();
      const branch = await this.resolveBranchWithClient(client, parsed.branchId);
      const response = await client.rest.createAgentHarborFsBranchDirectory(
        branch.id,
        parsed.path,
        this.expectedHeadFor(uri, branch.id),
      );
      this.recordMutation(uri, response);
      this.fireFileEvents([{ uri, type: vscode.FileChangeType.Created }]);
    } catch (error) {
      this.recordFileSystemError('create directory', error);
      throw this.mapFileSystemError(error, uri);
    }
  }

  async writeFile(
    uri: vscode.Uri,
    content: Uint8Array,
    options: { create: boolean; overwrite: boolean },
  ): Promise<void> {
    const parsed = await this.mutableBranch(uri);
    try {
      const exists = await this.pathExists(uri);
      if (exists && !options.overwrite) {
        throw vscode.FileSystemError.FileExists(uri);
      }
      if (!exists && !options.create) {
        throw vscode.FileSystemError.FileNotFound(uri);
      }

      const client = await this.daemonClient();
      const branch = await this.resolveBranchWithClient(client, parsed.branchId);
      const response = await client.rest.writeAgentHarborFsBranchFile(
        branch.id,
        parsed.path,
        content,
        this.expectedHeadFor(uri, branch.id),
      );
      this.recordMutation(uri, response);
      this.fireFileEvents([
        { uri, type: exists ? vscode.FileChangeType.Changed : vscode.FileChangeType.Created },
      ]);
    } catch (error) {
      this.recordFileSystemError('write', error);
      throw this.mapFileSystemError(error, uri);
    }
  }

  async delete(uri: vscode.Uri, options: { recursive: boolean }): Promise<void> {
    const parsed = await this.mutableBranch(uri);
    try {
      if (options.recursive !== true && (await this.directoryHasChildren(uri))) {
        throw vscode.FileSystemError.NoPermissions(
          'AgentHarborFS can delete only empty directories',
        );
      }
      const client = await this.daemonClient();
      const branch = await this.resolveBranchWithClient(client, parsed.branchId);
      const response = await client.rest.deleteAgentHarborFsBranchPath(
        branch.id,
        parsed.path,
        this.expectedHeadFor(uri, branch.id),
      );
      this.recordMutation(uri, response);
      this.fileHeadByUri.delete(uri.toString());
      this.fireFileEvents([{ uri, type: vscode.FileChangeType.Deleted }]);
    } catch (error) {
      this.recordFileSystemError('delete', error);
      throw this.mapFileSystemError(error, uri);
    }
  }

  async rename(
    oldUri: vscode.Uri,
    newUri: vscode.Uri,
    options: { overwrite: boolean },
  ): Promise<void> {
    const oldParsed = await this.mutableBranch(oldUri);
    const newParsed = await this.mutableBranch(newUri);
    if (oldParsed.branchId !== newParsed.branchId) {
      throw vscode.FileSystemError.NoPermissions(
        'AgentHarborFS rename cannot move across branches',
      );
    }
    try {
      if (!options.overwrite && (await this.pathExists(newUri))) {
        throw vscode.FileSystemError.FileExists(newUri);
      }
      const client = await this.daemonClient();
      const branch = await this.resolveBranchWithClient(client, oldParsed.branchId);
      const response = await client.rest.moveAgentHarborFsBranchPath(
        branch.id,
        { from: oldParsed.path, to: newParsed.path, overwrite: options.overwrite },
        this.expectedHeadFor(oldUri, branch.id),
      );
      this.recordMutation(oldUri, response);
      this.fileHeadByUri.delete(oldUri.toString());
      this.fileHeadByUri.set(newUri.toString(), response.headSnapshotId);
      this.fireFileEvents([
        { uri: oldUri, type: vscode.FileChangeType.Deleted },
        { uri: newUri, type: vscode.FileChangeType.Created },
      ]);
    } catch (error) {
      this.recordFileSystemError('rename', error);
      throw this.mapFileSystemError(error, oldUri);
    }
  }

  async resolveBranch(
    branchId: string,
  ): Promise<Awaited<ReturnType<AgentHarborDaemonClient['rest']['getAgentHarborFsBranch']>>> {
    const client = await this.daemonClient();
    return this.resolveBranchWithClient(client, branchId);
  }

  async openPreview(uriString: string): Promise<string> {
    this.lastOpen = { requestedUri: uriString, status: 'requested' };
    try {
      const uri = await this.resolveOpenUri(this.normalizePreviewUri(vscode.Uri.parse(uriString)));
      const document = await vscode.workspace.openTextDocument(uri);
      await vscode.window.showTextDocument(document, { preview: true, preserveFocus: false });
      const openedUri = uri.toString();
      this.lastOpen = { requestedUri: uriString, status: 'opened', openedUri };
      return openedUri;
    } catch (error) {
      const message = serializeError(error);
      this.lastOpen = { requestedUri: uriString, status: 'failed', error: message };
      this.output.appendLine(`Agent Harbor agentharborfs preview open failed: ${message}`);
      throw error;
    }
  }

  private async resolveOpenUri(uri: vscode.Uri): Promise<vscode.Uri> {
    const parsed = this.parseUri(uri);
    if (
      parsed.kind !== 'branch' ||
      parsed.branchId.length === 0 ||
      parsed.sessionId !== undefined
    ) {
      return uri;
    }

    try {
      const client = await this.daemonClient();
      const branches = await client.rest.listAgentHarborFsBranches({});
      const branch = branches.branches.find(
        candidate => candidate.id === parsed.branchId || candidate.name === parsed.branchId,
      );
      if (branch === undefined) {
        return uri;
      }
      return this.branchUri(branch.id, parsed.path, parsed.readOnly);
    } catch {
      return uri;
    }
  }

  private branchUri(branchId: string, pathValue: string, readOnly: boolean): vscode.Uri {
    const query = readOnly ? '?readonly=1' : '';
    return vscode.Uri.parse(
      `${SCHEME}://branches/${encodeURIComponent(branchId)}/${encodePathSegments(pathValue)}${query}`,
    );
  }

  private async mutableBranch(uri: vscode.Uri): Promise<ParsedAgentHarborFsUri> {
    const parsed = this.parseUri(uri);
    if (this.isReadOnly(parsed) || parsed.kind !== 'branch') {
      throw readonlyError(parsed);
    }
    if (parsed.branchId.length === 0 || parsed.path.length === 0) {
      throw vscode.FileSystemError.NoPermissions(
        'AgentHarborFS mutation requires a branch file path',
      );
    }

    const client = await this.daemonClient();
    const branchId = await this.branchIdForAgentHarborFsAccess(client, parsed.branchId);
    const status = await client.rest.getAgentHarborFsBranchStatus(branchId);
    if (!status.writable) {
      throw vscode.FileSystemError.NoPermissions(
        `AgentHarborFS branch ${branchId} is ${status.mutationMode}; writes are disabled`,
      );
    }
    this.branchHeadById.set(branchId, status.headSnapshotId);
    return { ...parsed, branchId };
  }

  private async pathExists(uri: vscode.Uri): Promise<boolean> {
    try {
      await this.stat(uri);
      return true;
    } catch (error) {
      if (error instanceof vscode.FileSystemError && error.code === 'FileNotFound') {
        return false;
      }
      if (serializeError(error).toLowerCase().includes('not found')) {
        return false;
      }
      throw error;
    }
  }

  private async directoryHasChildren(uri: vscode.Uri): Promise<boolean> {
    try {
      const stat = await this.stat(uri);
      if (stat.type !== vscode.FileType.Directory) {
        return false;
      }
      return (await this.readDirectory(uri)).length > 0;
    } catch {
      return false;
    }
  }

  private async findManifestEntry(
    parsed: ParsedAgentHarborFsUri,
  ): Promise<AgentHarborFsManifestEntry | undefined> {
    const manifest = await this.manifestForParsed(parsed);
    return manifest.entries.find(entry => entry.path === parsed.path);
  }

  private async manifestForParsed(parsed: ParsedAgentHarborFsUri): Promise<ManifestPage> {
    const client = await this.daemonClient();
    switch (parsed.kind) {
      case 'branch': {
        const branchId = await this.branchIdForAgentHarborFsAccess(client, parsed.branchId);
        const status = await client.rest.getAgentHarborFsBranchStatus(branchId);
        this.branchHeadById.set(branchId, status.headSnapshotId);
        return this.readBranchManifest(client, branchId);
      }
      case 'branch-base': {
        const branch = await this.resolveBranchWithClient(client, parsed.branchId);
        return this.readSnapshotManifest(client, parsed.snapshotId ?? branch.baseSnapshot.id);
      }
      case 'snapshot':
        return this.readSnapshotManifest(client, parsed.branchId);
      case 'share':
        if (parsed.share === undefined) {
          throw vscode.FileSystemError.FileNotFound(
            'AgentHarborFS share URI must include token, source kind, and source id',
          );
        }
        return parsed.share.sourceKind === 'branch'
          ? this.readBranchManifest(client, parsed.share.sourceId, parsed.share.token)
          : this.readSnapshotManifest(client, parsed.share.sourceId, parsed.share.token);
      case 'root':
        return {
          sourceKind: 'root',
          sourceId: '',
          snapshotId: '',
          algorithm: 'b3',
          manifestHash: '',
          entries: [],
          totalEntries: 0,
        };
    }
  }

  private async readBranchManifest(
    client: AgentHarborDaemonClient,
    branchId: string,
    token?: string,
  ): Promise<ManifestPage> {
    const entries: AgentHarborFsManifestEntry[] = [];
    let cursor: string | undefined;
    let last: ManifestPage | undefined;
    do {
      last = await client.rest.getAgentHarborFsBranchManifest(branchId, {
        ...(cursor !== undefined ? { cursor } : {}),
        ...(token !== undefined ? { token } : {}),
      });
      entries.push(...last.entries);
      cursor = last.nextCursor;
    } while (cursor !== undefined);
    if (last === undefined) {
      throw vscode.FileSystemError.FileNotFound(branchId);
    }
    return { ...last, entries };
  }

  private async readSnapshotManifest(
    client: AgentHarborDaemonClient,
    snapshotId: string,
    token?: string,
  ): Promise<ManifestPage> {
    const entries: AgentHarborFsManifestEntry[] = [];
    let cursor: string | undefined;
    let last: ManifestPage | undefined;
    do {
      last = await client.rest.getAgentHarborFsSnapshotManifest(snapshotId, {
        ...(cursor !== undefined ? { cursor } : {}),
        ...(token !== undefined ? { token } : {}),
      });
      entries.push(...last.entries);
      cursor = last.nextCursor;
    } while (cursor !== undefined);
    if (last === undefined) {
      throw vscode.FileSystemError.FileNotFound(snapshotId);
    }
    return { ...last, entries };
  }

  private async readManifestBlob(
    client: AgentHarborDaemonClient,
    parsed: ParsedAgentHarborFsUri,
    entry: AgentHarborFsManifestEntry,
  ): Promise<Blob> {
    const token = parsed.kind === 'share' ? parsed.share?.token : undefined;
    const document = await client.rest.readAgentHarborFsBlob('b3', entry.hash, token);
    return document.blob;
  }

  private expectedHeadFor(uri: vscode.Uri, branchId: string): string | undefined {
    return this.fileHeadByUri.get(uri.toString()) ?? this.branchHeadById.get(branchId);
  }

  private recordMutation(
    uri: vscode.Uri,
    mutation: Awaited<ReturnType<AgentHarborDaemonClient['rest']['writeAgentHarborFsBranchFile']>>,
  ): void {
    this.branchHeadById.set(mutation.branchId, mutation.headSnapshotId);
    this.fileHeadByUri.set(uri.toString(), mutation.headSnapshotId);
    this.lastMutation = {
      uri: uri.toString(),
      operation: mutation.operation,
      branchId: mutation.branchId,
      path: mutation.path,
      ...(mutation.destinationPath !== undefined
        ? { destinationPath: mutation.destinationPath }
        : {}),
      previousHeadSnapshotId: mutation.previousHeadSnapshotId,
      headSnapshotId: mutation.headSnapshotId,
      headContentId: mutation.headContentId,
    };
  }

  private fireFileEvents(events: vscode.FileChangeEvent[]): void {
    this.provider?.fire(events);
  }

  private startTestProviderWatch(uriString: string): { uri: string; watched: true } {
    const uri = vscode.Uri.parse(uriString);
    const key = uri.toString();
    this.testProviderWatchDisposables.get(key)?.dispose();
    this.testProviderWatchDisposables.set(key, this.watch(uri));
    return { uri: key, watched: true };
  }

  private clearTestProviderWatches(): void {
    for (const disposable of this.testProviderWatchDisposables.values()) {
      disposable.dispose();
    }
    this.testProviderWatchDisposables.clear();
  }

  private addWatchedUri(key: string): void {
    const nextCount = (this.watchRefCounts.get(key) ?? 0) + 1;
    this.watchRefCounts.set(key, nextCount);
    this.watchedUris.add(key);
  }

  private removeWatchedUri(key: string): void {
    const nextCount = (this.watchRefCounts.get(key) ?? 1) - 1;
    if (nextCount > 0) {
      this.watchRefCounts.set(key, nextCount);
      return;
    }
    this.watchRefCounts.delete(key);
    this.watchedUris.delete(key);
  }

  private watchedPathMatchesFile(watchedPath: string, filePath: string, oldPath?: string): boolean {
    return (
      watchedPath.length === 0 ||
      filePath === watchedPath ||
      pathContainsDirectory(watchedPath, filePath) ||
      oldPath === watchedPath ||
      (oldPath !== undefined && pathContainsDirectory(watchedPath, oldPath))
    );
  }

  private fileChangeTypeForStatus(status: string): vscode.FileChangeType {
    switch (status.toLowerCase()) {
      case 'added':
        return vscode.FileChangeType.Created;
      case 'deleted':
        return vscode.FileChangeType.Deleted;
      default:
        return vscode.FileChangeType.Changed;
    }
  }

  private fileEventsForBranchDiff(
    branchId: string,
    watchedUri: vscode.Uri,
    diff: AgentHarborFsBranchDiffResponse,
  ): vscode.FileChangeEvent[] {
    const parsed = this.parseUri(watchedUri);
    const events: vscode.FileChangeEvent[] = [];
    for (const file of diff.files) {
      if (!this.watchedPathMatchesFile(parsed.path, file.path, file.oldPath)) {
        continue;
      }
      events.push({
        uri: this.branchUri(branchId, file.path, false),
        type: this.fileChangeTypeForStatus(file.status),
      });
      if (file.oldPath !== undefined && file.oldPath !== file.path) {
        events.push({
          uri: this.branchUri(branchId, file.oldPath, false),
          type: vscode.FileChangeType.Deleted,
        });
      }
    }
    return events;
  }

  private async pollWatchedBranches(): Promise<number> {
    if (this.watchPollInFlight || this.watchedUris.size === 0) {
      return 0;
    }
    this.watchPollInFlight = true;
    try {
      const client = await this.daemonClient();
      const watchedByBranch = new Map<string, vscode.Uri[]>();
      for (const watched of this.watchedUris) {
        const uri = vscode.Uri.parse(watched);
        const parsed = this.parseUri(uri);
        if (parsed.kind !== 'branch' || parsed.branchId.length === 0) {
          continue;
        }
        const branchId = await this.branchIdForAgentHarborFsAccess(client, parsed.branchId);
        const uris = watchedByBranch.get(branchId) ?? [];
        uris.push(uri);
        watchedByBranch.set(branchId, uris);
      }

      const events: vscode.FileChangeEvent[] = [];
      for (const [branchId, uris] of watchedByBranch) {
        const status = await client.rest.getAgentHarborFsBranchStatus(branchId);
        const previousHead = this.branchHeadById.get(branchId);
        this.branchHeadById.set(branchId, status.headSnapshotId);
        if (previousHead === undefined || previousHead === status.headSnapshotId) {
          continue;
        }
        let diff: AgentHarborFsBranchDiffResponse | undefined;
        try {
          diff = await client.rest.diffAgentHarborFsBranch(branchId);
        } catch {
          diff = undefined;
        }
        for (const uri of uris) {
          if (diff !== undefined) {
            events.push(...this.fileEventsForBranchDiff(branchId, uri, diff));
          } else {
            events.push({ uri, type: vscode.FileChangeType.Changed });
          }
        }
      }
      if (events.length > 0) {
        this.fireFileEvents(events);
      }
      return events.length;
    } catch (error) {
      this.recordFileSystemError('watch refresh', error);
      return 0;
    } finally {
      this.watchPollInFlight = false;
    }
  }

  private async resolveBranchWithClient(
    client: AgentHarborDaemonClient,
    branchId: string,
  ): Promise<Awaited<ReturnType<AgentHarborDaemonClient['rest']['getAgentHarborFsBranch']>>> {
    try {
      return await client.rest.getAgentHarborFsBranch(branchId);
    } catch (error) {
      const branches = await client.rest.listAgentHarborFsBranches({});
      const namedBranch = branches.branches.find(branch => branch.name === branchId);
      if (namedBranch === undefined) {
        throw error;
      }
      return namedBranch;
    }
  }

  private async branchIdForAgentHarborFsAccess(
    client: AgentHarborDaemonClient,
    branchId: string,
  ): Promise<string> {
    try {
      await client.rest.getAgentHarborFsBranchStatus(branchId);
      return branchId;
    } catch {
      const branch = await this.resolveBranchWithClient(client, branchId);
      return branch.id;
    }
  }

  private mapFileSystemError(error: unknown, uri: vscode.Uri): Error {
    if (error instanceof vscode.FileSystemError) {
      return error;
    }
    if (error instanceof ApiClientError) {
      switch (error.status) {
        case 403:
          return vscode.FileSystemError.NoPermissions(error.message);
        case 404:
          return vscode.FileSystemError.FileNotFound(uri);
        case 409:
          return vscode.FileSystemError.FileExists(error.message);
        case 412:
          return staleWriteError(error);
      }
    }
    const message = serializeError(error);
    if (message.includes('404') || message.toLowerCase().includes('not found')) {
      return vscode.FileSystemError.FileNotFound(uri);
    }
    if (message.includes('403') || message.toLowerCase().includes('forbidden')) {
      return vscode.FileSystemError.NoPermissions(message);
    }
    return error instanceof Error ? error : new Error(message);
  }

  private recordFileSystemError(operation: string, error: unknown): void {
    this.lastError = serializeError(error);
    this.output.appendLine(`Agent Harbor agentharborfs ${operation} failed: ${this.lastError}`);
  }

  private recordActiveEditor(editor: vscode.TextEditor | undefined): void {
    const document = editor?.document;
    if (document?.uri.scheme !== SCHEME) {
      this.lastActive = undefined;
      return;
    }
    const parsed = this.parseUri(document.uri);
    const warning = this.isReadOnly(parsed) ? previewWarning(document.uri, parsed) : undefined;
    this.lastActive = {
      uri: document.uri.toString(),
      branchId: parsed.branchId,
      path: parsed.path,
      readOnly: this.isReadOnly(parsed),
      ...(warning !== undefined ? { warning } : {}),
    };
  }

  private async daemonClient(): Promise<AgentHarborDaemonClient> {
    let diagnostics = this.daemonApi.getDiagnostics();
    if (diagnostics.status !== 'connected' || !diagnostics.endpoint) {
      diagnostics = await this.daemonApi.refreshDaemonStatus();
    }
    if (diagnostics.status !== 'connected' || !diagnostics.endpoint) {
      throw new Error(diagnostics.lastError ?? 'Agent Harbor daemon is not connected');
    }
    return createDaemonClient(diagnostics.endpoint);
  }
}
