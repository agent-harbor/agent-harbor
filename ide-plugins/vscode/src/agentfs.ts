/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import * as vscode from 'vscode';

import { createDaemonClient, type AgentHarborDaemonClient } from './daemon-client.js';
import type { AgentHarborExtensionApi } from './extension.js';

const SCHEME = 'agentfs';
const OPEN_PREVIEW_COMMAND = 'agentHarbor.agentfs.openPreview';
const TEST_STATE_COMMAND = 'agentHarbor.test.agentfs.state';
const TEST_OPEN_COMMAND = 'agentHarbor.test.agentfs.open';

export interface ParsedAgentFsUri {
  branchId: string;
  path: string;
  sessionId?: string;
  snapshotId?: string;
}

export interface AgentFsPreviewDiagnostics {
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

function serializeError(error: unknown): string {
  if (error instanceof Error) {
    return error.message;
  }
  return String(error);
}

function encodePathSegments(value: string): string {
  return value.split('/').map(encodeURIComponent).join('/');
}

function decodePathSegments(value: string): string {
  return value
    .split('/')
    .filter(segment => segment.length > 0)
    .map(decodeURIComponent)
    .join('/');
}

function previewWarning(uri: vscode.Uri, parsed: ParsedAgentFsUri): string {
  return `AgentFS preview is read-only: ${parsed.branchId}/${parsed.path || uri.path}`;
}

function directoryStat(): vscode.FileStat {
  return { type: vscode.FileType.Directory, ctime: 0, mtime: 0, size: 0 };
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
    type: rest.length > 0 ? vscode.FileType.Directory : vscode.FileType.File,
  };
}

function noPermissions(): never {
  throw vscode.FileSystemError.NoPermissions('agentfs previews are read-only');
}

class AgentFsFileSystemProvider implements vscode.FileSystemProvider {
  private readonly emitter = new vscode.EventEmitter<vscode.FileChangeEvent[]>();
  readonly onDidChangeFile = this.emitter.event;

  constructor(private readonly owner: AgentFsController) {}

  watch(): vscode.Disposable {
    return new vscode.Disposable(() => {});
  }

  async stat(uri: vscode.Uri): Promise<vscode.FileStat> {
    const parsed = this.owner.parseUri(uri);
    if (parsed.path.length === 0) {
      if (parsed.branchId.length > 0) {
        await this.owner.resolveBranch(parsed.branchId);
      }
      return directoryStat();
    }

    if (await this.owner.isDirectory(parsed)) {
      return directoryStat();
    }

    const bytes = await this.readFile(uri);
    return {
      type: vscode.FileType.File,
      ctime: 0,
      mtime: 0,
      size: bytes.byteLength,
    };
  }

  async readDirectory(uri: vscode.Uri): Promise<[string, vscode.FileType][]> {
    const parsed = this.owner.parseUri(uri);
    if (parsed.branchId.length === 0 && parsed.path.length === 0) {
      return this.owner.readBranchRootDirectory();
    }
    return this.owner.readBranchDirectory(parsed);
  }

  async readFile(uri: vscode.Uri): Promise<Uint8Array> {
    return this.owner.readFile(uri);
  }

  createDirectory(): void {
    noPermissions();
  }

  writeFile(): void {
    noPermissions();
  }

  delete(): void {
    noPermissions();
  }

  rename(): void {
    noPermissions();
  }
}

class AgentFsPreviewCodeLensProvider implements vscode.CodeLensProvider {
  constructor(private readonly owner: AgentFsController) {}

  provideCodeLenses(document: vscode.TextDocument): vscode.CodeLens[] {
    if (document.uri.scheme !== SCHEME) {
      return [];
    }
    const parsed = this.owner.parseUri(document.uri);
    const title = previewWarning(document.uri, parsed);
    return [
      new vscode.CodeLens(new vscode.Range(0, 0, 0, 0), {
        title,
        command: '',
      }),
    ];
  }
}

export class AgentFsController implements vscode.Disposable {
  private readonly disposables: vscode.Disposable[] = [];
  private lastActive: AgentFsPreviewDiagnostics['active'];
  private lastOpen: AgentFsPreviewDiagnostics['lastOpen'];
  private lastError: string | undefined;

  constructor(
    private readonly output: vscode.OutputChannel,
    private readonly daemonApi: Pick<
      AgentHarborExtensionApi,
      'getDiagnostics' | 'refreshDaemonStatus'
    >,
  ) {}

  start(): void {
    const provider = new AgentFsFileSystemProvider(this);
    const codeLensProvider = new AgentFsPreviewCodeLensProvider(this);
    this.disposables.push(
      vscode.workspace.registerFileSystemProvider(SCHEME, provider, {
        isReadonly: true,
        isCaseSensitive: true,
      }),
      vscode.languages.registerCodeLensProvider({ scheme: SCHEME }, codeLensProvider),
      vscode.window.onDidChangeActiveTextEditor(editor => this.recordActiveEditor(editor)),
      vscode.commands.registerCommand(OPEN_PREVIEW_COMMAND, (uri: string) => this.openPreview(uri)),
      vscode.commands.registerCommand(TEST_STATE_COMMAND, () => this.diagnostics()),
      vscode.commands.registerCommand(TEST_OPEN_COMMAND, (uri: string) => this.openPreview(uri)),
    );
    this.recordActiveEditor(vscode.window.activeTextEditor);
  }

  dispose(): void {
    for (const disposable of this.disposables.splice(0)) {
      disposable.dispose();
    }
  }

  diagnostics(): AgentFsPreviewDiagnostics {
    return {
      ...(this.lastActive !== undefined ? { active: this.lastActive } : {}),
      ...(this.lastOpen !== undefined ? { lastOpen: this.lastOpen } : {}),
      ...(this.lastError !== undefined ? { lastError: this.lastError } : {}),
    };
  }

  parseUri(uri: vscode.Uri): ParsedAgentFsUri {
    const query = new URLSearchParams(uri.query);
    const sessionId = query.get('sessionId') ?? undefined;
    const snapshotId = query.get('snapshotId') ?? undefined;
    const queryPath = query.get('path') ?? undefined;
    const authority = decodeURIComponent(uri.authority);
    const uriPath = decodePathSegments(uri.path);

    if (authority === 'branches') {
      const [branchId, ...pathSegments] = uriPath.split('/').filter(Boolean);
      if (branchId === undefined || branchId.length === 0) {
        return { branchId: '', path: '' };
      }
      return {
        branchId,
        path: queryPath ?? pathSegments.join('/'),
        ...(sessionId !== undefined ? { sessionId } : {}),
        ...(snapshotId !== undefined ? { snapshotId } : {}),
      };
    }

    if (authority.length === 0) {
      const [branchId, ...pathSegments] = uriPath.split('/').filter(Boolean);
      if (branchId !== undefined && branchId.length > 0) {
        return {
          branchId,
          path: queryPath ?? pathSegments.join('/'),
          ...(sessionId !== undefined ? { sessionId } : {}),
          ...(snapshotId !== undefined ? { snapshotId } : {}),
        };
      }
      return { branchId: '', path: '' };
    }

    return {
      branchId: authority,
      path: queryPath ?? uriPath,
      ...(sessionId !== undefined ? { sessionId } : {}),
      ...(snapshotId !== undefined ? { snapshotId } : {}),
    };
  }

  normalizePreviewUri(uri: vscode.Uri): vscode.Uri {
    const parsed = this.parseUri(uri);
    if (parsed.branchId.length === 0) {
      return uri;
    }
    return vscode.Uri.parse(
      `${SCHEME}://${encodeURIComponent(parsed.branchId)}/${encodePathSegments(parsed.path)}`,
    );
  }

  async readBranchRootDirectory(): Promise<[string, vscode.FileType][]> {
    try {
      const client = await this.daemonClient();
      const branches = await client.rest.listAgentFsBranches({});
      return branches.branches
        .map(branch => [branch.id, vscode.FileType.Directory] satisfies [string, vscode.FileType])
        .sort(([left], [right]) => left.localeCompare(right));
    } catch (error) {
      this.recordFileSystemError('directory read', error);
      throw error;
    }
  }

  async readBranchDirectory(parsed: ParsedAgentFsUri): Promise<[string, vscode.FileType][]> {
    try {
      const client = await this.daemonClient();
      const branch = await this.resolveBranchWithClient(client, parsed.branchId);
      const diff = await client.rest.diffAgentFsBranch(branch.id);
      const entries = new Map<string, vscode.FileType>();
      const fileEntriesToValidate: string[] = [];

      for (const file of diff.files) {
        if (file.status === 'deleted') {
          continue;
        }
        const entry = childEntry(parsed.path, file.path);
        if (entry === undefined) {
          continue;
        }
        const existing = entries.get(entry.name);
        if (existing === vscode.FileType.Directory) {
          continue;
        }
        entries.set(entry.name, entry.type);
        if (entry.type === vscode.FileType.File) {
          fileEntriesToValidate.push(file.path);
        }
      }

      if (entries.size === 0 && parsed.path.length > 0) {
        await this.throwReadDirectoryPathError(client, branch.id, parsed.path);
      }

      for (const filePath of fileEntriesToValidate) {
        await client.rest.readAgentFsBranchFile(branch.id, filePath, 'bytes=0-0');
      }

      return Array.from(entries.entries()).sort(([left], [right]) => left.localeCompare(right));
    } catch (error) {
      this.recordFileSystemError('directory read', error);
      if (error instanceof vscode.FileSystemError) {
        throw error;
      }
      if (serializeError(error).includes('404')) {
        throw vscode.FileSystemError.FileNotFound(`${parsed.branchId}/${parsed.path}`);
      }
      throw error;
    }
  }

  async isDirectory(parsed: ParsedAgentFsUri): Promise<boolean> {
    try {
      const client = await this.daemonClient();
      const branch = await this.resolveBranchWithClient(client, parsed.branchId);
      const diff = await client.rest.diffAgentFsBranch(branch.id);
      return diff.files.some(
        file => file.status !== 'deleted' && pathContainsDirectory(parsed.path, file.path),
      );
    } catch {
      return false;
    }
  }

  async resolveBranch(
    branchId: string,
  ): Promise<Awaited<ReturnType<AgentHarborDaemonClient['rest']['getAgentFsBranch']>>> {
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
      this.output.appendLine(`Agent Harbor agentfs preview open failed: ${message}`);
      throw error;
    }
  }

  private async resolveOpenUri(uri: vscode.Uri): Promise<vscode.Uri> {
    const parsed = this.parseUri(uri);
    if (parsed.branchId.length === 0 || parsed.sessionId !== undefined) {
      return uri;
    }

    try {
      const client = await this.daemonClient();
      const branches = await client.rest.listAgentFsBranches({});
      const branch = branches.branches.find(
        candidate => candidate.id === parsed.branchId || candidate.name === parsed.branchId,
      );
      if (branch === undefined || branch.id === parsed.branchId) {
        return uri;
      }
      return vscode.Uri.parse(
        `${SCHEME}://${encodeURIComponent(branch.id)}/${encodePathSegments(parsed.path)}`,
      );
    } catch {
      return uri;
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

      const document = await this.readBranchFile(client, parsed);
      return new Uint8Array(await document.blob.arrayBuffer());
    } catch (error) {
      this.lastError = serializeError(error);
      this.output.appendLine(`Agent Harbor agentfs read failed: ${this.lastError}`);
      if (this.lastError.includes('404') || this.lastError.toLowerCase().includes('not found')) {
        throw vscode.FileSystemError.FileNotFound(uri);
      }
      throw error;
    }
  }

  private async throwReadDirectoryPathError(
    client: AgentHarborDaemonClient,
    branchId: string,
    directoryPath: string,
  ): Promise<never> {
    try {
      await client.rest.readAgentFsBranchFile(branchId, directoryPath, 'bytes=0-0');
      throw vscode.FileSystemError.FileNotADirectory(`${branchId}/${directoryPath}`);
    } catch (error) {
      if (error instanceof vscode.FileSystemError) {
        throw error;
      }
      throw vscode.FileSystemError.FileNotFound(`${branchId}/${directoryPath}`);
    }
  }

  private async readBranchFile(
    client: AgentHarborDaemonClient,
    parsed: ParsedAgentFsUri,
  ): Promise<Awaited<ReturnType<AgentHarborDaemonClient['rest']['readAgentFsBranchFile']>>> {
    try {
      return await client.rest.readAgentFsBranchFile(parsed.branchId, parsed.path);
    } catch (error) {
      const branches = await client.rest.listAgentFsBranches({});
      const namedBranch = branches.branches.find(branch => branch.name === parsed.branchId);
      if (namedBranch === undefined) {
        throw error;
      }
      return client.rest.readAgentFsBranchFile(namedBranch.id, parsed.path);
    }
  }

  private async resolveBranchWithClient(
    client: AgentHarborDaemonClient,
    branchId: string,
  ): Promise<Awaited<ReturnType<AgentHarborDaemonClient['rest']['getAgentFsBranch']>>> {
    try {
      return await client.rest.getAgentFsBranch(branchId);
    } catch (error) {
      const branches = await client.rest.listAgentFsBranches({});
      const namedBranch = branches.branches.find(branch => branch.name === branchId);
      if (namedBranch === undefined) {
        throw error;
      }
      return namedBranch;
    }
  }

  private recordFileSystemError(operation: string, error: unknown): void {
    this.lastError = serializeError(error);
    this.output.appendLine(`Agent Harbor agentfs ${operation} failed: ${this.lastError}`);
  }

  private recordActiveEditor(editor: vscode.TextEditor | undefined): void {
    const document = editor?.document;
    if (document?.uri.scheme !== SCHEME) {
      this.lastActive = undefined;
      return;
    }
    const parsed = this.parseUri(document.uri);
    this.lastActive = {
      uri: document.uri.toString(),
      branchId: parsed.branchId,
      path: parsed.path,
      readOnly: true,
      warning: previewWarning(document.uri, parsed),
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
