/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import fs from 'node:fs/promises';
import path from 'node:path';

import * as vscode from 'vscode';

import { isE2eEvidenceEnabled, writeE2eEvidenceSync } from './e2e-evidence.js';
import type { FocusOrOpenTaskBranchRequest } from './window-broker.js';

const OPEN_TERMINAL_COMMAND = 'agentHarbor.openTerminalInFocused';
const SCOPE_SEARCH_COMMAND = 'agentHarbor.scopeSearchToFocused';
const TEST_STATE_COMMAND = 'agentHarbor.test.workspaceFolders.state';
const TEST_FOCUS_COMMAND = 'agentHarbor.test.workspaceFolders.focusTaskBranch';
const TEST_PROTOCOL_FOCUS_COMMAND = 'agentHarbor.test.workspaceFolders.focusProtocolBranch';

export type WorkspaceMode =
  | 'window-per-task'
  | 'multi-root-worktrees'
  | 'protocol-branch-workspace'
  | 'single-window-live-retarget';

export interface WorkspaceFolderFocusResult {
  action:
    | 'focused-existing-folder'
    | 'added-workspace-folder'
    | 'focused-existing-protocol-folder'
    | 'replaced-protocol-folder'
    | 'added-protocol-folder';
  taskId?: string;
  branchId?: string;
  branchPath: string;
  folderUri: string;
  folderName: string;
  workspaceFolderIndex: number;
  workspaceFolderEventDelta: number;
}

export interface ScopedSearchResult {
  taskId?: string;
  branchPath: string;
  query: string;
  files: Array<{ path: string; matches: number }>;
}

export interface WorkspaceFoldersDiagnostics {
  mode: WorkspaceMode;
  focused?: {
    taskId?: string;
    branchId?: string;
    branchPath: string;
    folderUri: string;
    folderName: string;
  };
  workspaceFolderEvents: number;
  lastFocus?: WorkspaceFolderFocusResult;
  lastScopedSearch?: ScopedSearchResult;
  builtInGit?: {
    active: boolean;
    detectWorktrees: boolean;
    repositories: string[];
  };
}

type BuiltInGitDiagnostics = NonNullable<WorkspaceFoldersDiagnostics['builtInGit']>;

function normalizePathForCompare(value: string): string {
  const normalized = path.resolve(value);
  return process.platform === 'win32' ? normalized.toLowerCase() : normalized;
}

function pathsEqual(left: string, right: string): boolean {
  return normalizePathForCompare(left) === normalizePathForCompare(right);
}

function currentWorkspaceMode(): WorkspaceMode {
  const configured = vscode.workspace
    .getConfiguration('agentHarbor')
    .get<WorkspaceMode>('workspaceMode', 'window-per-task');
  return configured === 'single-window-live-retarget' ? 'protocol-branch-workspace' : configured;
}

function folderNameFor(request: FocusOrOpenTaskBranchRequest, branchPath: string): string {
  const taskId = request.taskId?.trim();
  return taskId && taskId.length > 0 ? taskId : path.basename(branchPath);
}

function workspaceFolderForPath(branchPath: string): vscode.WorkspaceFolder | undefined {
  return vscode.workspace.workspaceFolders?.find(
    folder => folder.uri.scheme === 'file' && pathsEqual(folder.uri.fsPath, branchPath),
  );
}

function branchFsFolderUri(branchId: string): vscode.Uri {
  return vscode.Uri.parse(`agentharborfs://branches/${encodeURIComponent(branchId)}/`);
}

function urisEqual(left: vscode.Uri, right: vscode.Uri): boolean {
  return left.toString() === right.toString();
}

function workspaceFolderForUri(uri: vscode.Uri): vscode.WorkspaceFolder | undefined {
  return vscode.workspace.workspaceFolders?.find(folder => urisEqual(folder.uri, uri));
}

function firstProtocolFolderIndex(): number | undefined {
  return vscode.workspace.workspaceFolders?.find(folder => folder.uri.scheme === 'agentharborfs')
    ?.index;
}

function protocolFileUri(
  folderUri: vscode.Uri,
  filePath: string | undefined,
): vscode.Uri | undefined {
  const normalized = filePath?.trim();
  if (!normalized) {
    return undefined;
  }
  return vscode.Uri.joinPath(folderUri, ...normalized.split('/').filter(Boolean));
}

function protocolBranchIdForFolder(folder: vscode.WorkspaceFolder): string | undefined {
  if (folder.uri.scheme !== 'agentharborfs' || folder.uri.authority !== 'branches') {
    return undefined;
  }
  const [branchId] = folder.uri.path.split('/').filter(Boolean);
  return branchId === undefined || branchId.length === 0 ? undefined : decodeURIComponent(branchId);
}

async function fileContains(uri: vscode.Uri, query: string): Promise<number> {
  if (query.length === 0) {
    return 1;
  }
  try {
    const text = await fs.readFile(uri.fsPath, 'utf8');
    return text.split(query).length - 1;
  } catch {
    return 0;
  }
}

export class WorkspaceFoldersVM implements vscode.Disposable {
  private readonly disposables: vscode.Disposable[] = [];
  private focused: WorkspaceFolderFocusResult | undefined;
  private workspaceFolderEvents = 0;
  private lastScopedSearch: ScopedSearchResult | undefined;

  constructor(private readonly output: vscode.OutputChannel) {}

  start(): void {
    this.disposables.push(
      vscode.workspace.onDidChangeWorkspaceFolders(() => {
        this.workspaceFolderEvents += 1;
      }),
      vscode.commands.registerCommand(OPEN_TERMINAL_COMMAND, () => this.openTerminalInFocused()),
      vscode.commands.registerCommand(SCOPE_SEARCH_COMMAND, (query?: string, glob?: string) =>
        this.scopeSearchToFocused(query, glob),
      ),
      vscode.commands.registerCommand(TEST_STATE_COMMAND, () => this.diagnostics()),
      vscode.commands.registerCommand(TEST_FOCUS_COMMAND, (request: FocusOrOpenTaskBranchRequest) =>
        this.focusTaskBranch(request),
      ),
      vscode.commands.registerCommand(
        TEST_PROTOCOL_FOCUS_COMMAND,
        (request: FocusOrOpenTaskBranchRequest) => this.focusProtocolTaskBranch(request),
      ),
    );
    if (isE2eEvidenceEnabled()) {
      const timer = setTimeout(() => void this.recordRestoredProtocolWorkspaceEvidence(), 0);
      this.disposables.push(new vscode.Disposable(() => clearTimeout(timer)));
    }
  }

  dispose(): void {
    for (const disposable of this.disposables.splice(0)) {
      disposable.dispose();
    }
  }

  mode(): WorkspaceMode {
    return currentWorkspaceMode();
  }

  async focusTaskBranch(
    request: FocusOrOpenTaskBranchRequest,
  ): Promise<WorkspaceFolderFocusResult> {
    const branchPath = request.branchPath.trim();
    if (!branchPath) {
      throw new Error('Task branch path is not available');
    }

    await this.activateBuiltInGit();

    const existing = workspaceFolderForPath(branchPath);
    if (existing !== undefined) {
      const result = this.resultForFolder('focused-existing-folder', request, existing, 0);
      this.focused = result;
      return result;
    }

    const folderName = folderNameFor(request, branchPath);
    const index = vscode.workspace.workspaceFolders?.length ?? 0;
    const folderEvent = this.waitForWorkspaceFolderEvent(branchPath);
    const added = vscode.workspace.updateWorkspaceFolders(index, 0, {
      uri: vscode.Uri.file(branchPath),
      name: folderName,
    });
    if (!added) {
      throw new Error(`Failed to add Agent Harbor task workspace folder: ${branchPath}`);
    }

    const localEvents = await folderEvent;
    const folder = workspaceFolderForPath(branchPath);
    if (folder === undefined) {
      throw new Error(`Workspace folder was not added: ${branchPath}`);
    }
    const result = this.resultForFolder('added-workspace-folder', request, folder, localEvents);
    this.focused = result;
    return result;
  }

  async focusProtocolTaskBranch(
    request: FocusOrOpenTaskBranchRequest,
  ): Promise<WorkspaceFolderFocusResult> {
    const branchId = request.branchId?.trim();
    if (!branchId) {
      throw new Error('Task AgentHarborFS branch id is not available');
    }
    const branchPath = request.branchPath.trim();
    if (!branchPath) {
      throw new Error('Task branch path is not available');
    }

    const uri = branchFsFolderUri(branchId);
    await this.openRequestedProtocolFile(uri, request);
    const existing = workspaceFolderForUri(uri);
    if (existing !== undefined) {
      const result = this.resultForFolder('focused-existing-protocol-folder', request, existing, 0);
      this.recordProtocolFocusEvidence('before-focused-assignment', request, result);
      this.focused = result;
      this.recordProtocolFocusEvidence('focused', request, result);
      return result;
    }

    const folderName = folderNameFor(request, branchPath);
    const replaceIndex = firstProtocolFolderIndex();
    const index = replaceIndex ?? vscode.workspace.workspaceFolders?.length ?? 0;
    const deleteCount = replaceIndex === undefined ? 0 : 1;
    const folderEvent = this.waitForWorkspaceFolderUriEvent(uri);
    writeE2eEvidenceSync('protocol-workspace-update-requested', {
      kind: 'protocol-workspace-update-requested',
      mode: this.mode(),
      taskId: request.taskId,
      branchId,
      branchPath,
      uri: uri.toString(),
      index,
      deleteCount,
      workspaceFolderUris: this.currentWorkspaceFolderUris(),
    });
    const added = vscode.workspace.updateWorkspaceFolders(index, deleteCount, {
      uri,
      name: folderName,
    });
    writeE2eEvidenceSync('protocol-workspace-update-returned', {
      kind: 'protocol-workspace-update-returned',
      mode: this.mode(),
      taskId: request.taskId,
      branchId,
      branchPath,
      uri: uri.toString(),
      index,
      deleteCount,
      added,
      workspaceFolderUris: this.currentWorkspaceFolderUris(),
    });
    if (!added) {
      throw new Error(`Failed to add Agent Harbor BranchFS workspace folder: ${uri.toString()}`);
    }

    const folder = workspaceFolderForUri(uri);
    if (folder === undefined) {
      throw new Error(`BranchFS workspace folder was not added: ${uri.toString()}`);
    }
    const result = this.resultForFolder(
      replaceIndex === undefined ? 'added-protocol-folder' : 'replaced-protocol-folder',
      request,
      folder,
      0,
    );
    this.recordProtocolFocusEvidence('before-focused-assignment', request, result);
    this.focused = result;
    this.recordProtocolFocusEvidence('focused', request, result);
    void folderEvent
      .then(localEvents => {
        writeE2eEvidenceSync('protocol-workspace-folder-event-after-focus', {
          kind: 'protocol-workspace-folder-event-after-focus',
          mode: this.mode(),
          taskId: request.taskId,
          branchId,
          branchPath,
          uri: uri.toString(),
          localEventCount: localEvents,
          workspaceFolderEvents: this.workspaceFolderEvents,
          workspaceFolderUris: this.currentWorkspaceFolderUris(),
        });
      })
      .catch(error => {
        writeE2eEvidenceSync('protocol-workspace-folder-event-timeout', {
          kind: 'protocol-workspace-folder-event-timeout',
          mode: this.mode(),
          taskId: request.taskId,
          branchId,
          branchPath,
          uri: uri.toString(),
          error: error instanceof Error ? error.message : String(error),
          workspaceFolderUris: this.currentWorkspaceFolderUris(),
        });
      });
    this.output.appendLine(
      `Agent Harbor focused BranchFS protocol workspace ${uri.toString()} for ${request.taskId ?? branchId}`,
    );
    return result;
  }

  private async openRequestedProtocolFile(
    folderUri: vscode.Uri,
    request: FocusOrOpenTaskBranchRequest,
  ): Promise<void> {
    const fileUri = protocolFileUri(folderUri, request.filePath);
    if (fileUri === undefined) {
      return;
    }
    const document = await vscode.workspace.openTextDocument(fileUri);
    await vscode.window.showTextDocument(document, { preview: false, preserveFocus: false });
  }

  async openTerminalInFocused(): Promise<string> {
    const focused = this.requireFocused();
    if (!focused.folderUri.startsWith('file:')) {
      await this.showVirtualWorkspaceWarning(focused);
      return focused.branchPath;
    }
    const terminal = vscode.window.createTerminal({
      name: focused.taskId ? `Agent Harbor: ${focused.taskId}` : 'Agent Harbor Task',
      cwd: focused.branchPath,
    });
    terminal.show();
    return focused.branchPath;
  }

  async scopeSearchToFocused(query = '', glob = '**/*'): Promise<ScopedSearchResult> {
    const focused = this.requireFocused();
    if (!focused.folderUri.startsWith('file:')) {
      await this.showVirtualWorkspaceWarning(focused);
      return {
        ...(focused.taskId !== undefined ? { taskId: focused.taskId } : {}),
        branchPath: focused.branchPath,
        query,
        files: [],
      };
    }
    const folder = workspaceFolderForPath(focused.branchPath);
    if (folder === undefined) {
      throw new Error(`Focused task folder is no longer in the workspace: ${focused.branchPath}`);
    }

    const files = await vscode.workspace.findFiles(
      new vscode.RelativePattern(folder, glob),
      '**/.git/**',
      500,
    );
    const matches: ScopedSearchResult['files'] = [];
    for (const uri of files) {
      if (uri.scheme !== 'file') {
        continue;
      }
      const count = await fileContains(uri, query);
      if (count > 0) {
        matches.push({
          path: path.relative(focused.branchPath, uri.fsPath).split(path.sep).join('/'),
          matches: count,
        });
      }
    }

    const result: ScopedSearchResult = {
      ...(focused.taskId !== undefined ? { taskId: focused.taskId } : {}),
      branchPath: focused.branchPath,
      query,
      files: matches.sort((left, right) => left.path.localeCompare(right.path)),
    };
    this.lastScopedSearch = result;

    try {
      await vscode.commands.executeCommand('workbench.action.findInFiles', {
        query,
        filesToInclude: new vscode.RelativePattern(folder, glob),
        triggerSearch: query.length > 0,
      });
    } catch (error) {
      this.output.appendLine(`Agent Harbor scoped search UI command failed: ${String(error)}`);
    }

    return result;
  }

  async diagnostics(): Promise<WorkspaceFoldersDiagnostics> {
    return {
      mode: this.mode(),
      ...(this.focused !== undefined
        ? {
            focused: {
              ...(this.focused.taskId !== undefined ? { taskId: this.focused.taskId } : {}),
              ...(this.focused.branchId !== undefined ? { branchId: this.focused.branchId } : {}),
              branchPath: this.focused.branchPath,
              folderUri: this.focused.folderUri,
              folderName: this.focused.folderName,
            },
          }
        : {}),
      workspaceFolderEvents: this.workspaceFolderEvents,
      ...(this.focused !== undefined ? { lastFocus: this.focused } : {}),
      ...(this.lastScopedSearch !== undefined ? { lastScopedSearch: this.lastScopedSearch } : {}),
      builtInGit: await this.gitDiagnostics(),
    };
  }

  private resultForFolder(
    action: WorkspaceFolderFocusResult['action'],
    request: FocusOrOpenTaskBranchRequest,
    folder: vscode.WorkspaceFolder,
    workspaceFolderEventDelta: number,
  ): WorkspaceFolderFocusResult {
    return {
      action,
      ...(request.taskId !== undefined ? { taskId: request.taskId } : {}),
      ...(request.branchId !== undefined ? { branchId: request.branchId } : {}),
      branchPath: folder.uri.scheme === 'file' ? folder.uri.fsPath : request.branchPath,
      folderUri: folder.uri.toString(),
      folderName: folder.name,
      workspaceFolderIndex: folder.index,
      workspaceFolderEventDelta,
    };
  }

  private async waitForWorkspaceFolderEvent(branchPath: string): Promise<number> {
    return new Promise((resolve, reject) => {
      let events = 0;
      const timeout = setTimeout(() => {
        subscription.dispose();
        reject(new Error(`Workspace folder event did not arrive for: ${branchPath}`));
      }, 5000);
      const subscription = vscode.workspace.onDidChangeWorkspaceFolders(() => {
        events += 1;
        const folder = workspaceFolderForPath(branchPath);
        if (folder === undefined) {
          return;
        }
        clearTimeout(timeout);
        subscription.dispose();
        resolve(events);
      });
    });
  }

  private async waitForWorkspaceFolderUriEvent(uri: vscode.Uri): Promise<number> {
    return new Promise((resolve, reject) => {
      let events = 0;
      const timeout = setTimeout(() => {
        subscription.dispose();
        reject(new Error(`Workspace folder event did not arrive for: ${uri.toString()}`));
      }, 5000);
      const subscription = vscode.workspace.onDidChangeWorkspaceFolders(() => {
        events += 1;
        const folder = workspaceFolderForUri(uri);
        if (folder === undefined) {
          return;
        }
        writeE2eEvidenceSync('protocol-workspace-folder-event', {
          kind: 'protocol-workspace-folder-event',
          mode: this.mode(),
          eventCount: this.workspaceFolderEvents,
          localEventCount: events,
          targetUri: uri.toString(),
          workspaceFolderUris: this.currentWorkspaceFolderUris(),
        });
        clearTimeout(timeout);
        subscription.dispose();
        resolve(events);
      });
    });
  }

  private recordProtocolFocusEvidence(
    phase: 'before-focused-assignment' | 'focused',
    request: FocusOrOpenTaskBranchRequest,
    result: WorkspaceFolderFocusResult,
  ): void {
    writeE2eEvidenceSync('protocol-workspace-focus', {
      kind: 'protocol-workspace-focus',
      phase,
      mode: this.mode(),
      workspaceFolderEvents: this.workspaceFolderEvents,
      workspaceFolderUris: this.currentWorkspaceFolderUris(),
      focused:
        this.focused === undefined
          ? undefined
          : {
              ...(this.focused.taskId !== undefined ? { taskId: this.focused.taskId } : {}),
              ...(this.focused.branchId !== undefined ? { branchId: this.focused.branchId } : {}),
              branchPath: this.focused.branchPath,
              folderUri: this.focused.folderUri,
              folderName: this.focused.folderName,
            },
      request: {
        ...(request.taskId !== undefined ? { taskId: request.taskId } : {}),
        ...(request.branchId !== undefined ? { branchId: request.branchId } : {}),
        branchPath: request.branchPath,
        ...(request.filePath !== undefined ? { filePath: request.filePath } : {}),
      },
      result,
    });
  }

  private currentWorkspaceFolderUris(): string[] {
    return (vscode.workspace.workspaceFolders ?? []).map(folder => folder.uri.toString());
  }

  private async recordRestoredProtocolWorkspaceEvidence(): Promise<void> {
    if (!isE2eEvidenceEnabled()) {
      return;
    }

    for (const folder of vscode.workspace.workspaceFolders ?? []) {
      const branchId = protocolBranchIdForFolder(folder);
      if (branchId === undefined) {
        continue;
      }
      writeE2eEvidenceSync('protocol-workspace-restored', {
        kind: 'protocol-workspace-restored',
        mode: this.mode(),
        branchId,
        uri: folder.uri.toString(),
        workspaceFolderUris: this.currentWorkspaceFolderUris(),
      });
      return;
    }
  }

  private requireFocused(): WorkspaceFolderFocusResult {
    if (this.focused === undefined) {
      throw new Error('No Agent Harbor task is focused in this workspace.');
    }
    return this.focused;
  }

  private async activateBuiltInGit(): Promise<void> {
    try {
      const gitConfig = vscode.workspace.getConfiguration('git');
      if (gitConfig.get<boolean>('detectWorktrees', true) !== true) {
        await gitConfig.update('detectWorktrees', true, vscode.ConfigurationTarget.Workspace);
      }
      await vscode.extensions.getExtension('vscode.git')?.activate();
    } catch (error) {
      this.output.appendLine(
        `Agent Harbor could not activate built-in Git worktree support: ${String(error)}`,
      );
    }
  }

  private async showVirtualWorkspaceWarning(focused: WorkspaceFolderFocusResult): Promise<void> {
    const action = 'Open real branch path';
    const selected = await vscode.window.showWarningMessage(
      'This Agent Harbor workspace is backed by BranchFS. Commands that require a local disk path are unavailable in the virtual workspace.',
      action,
    );
    if (selected === action) {
      await vscode.commands.executeCommand(
        'vscode.openFolder',
        vscode.Uri.file(focused.branchPath),
        {
          forceNewWindow: false,
        },
      );
    }
  }

  private async gitDiagnostics(): Promise<BuiltInGitDiagnostics> {
    const extension = vscode.extensions.getExtension('vscode.git');
    if (extension === undefined) {
      return { active: false, detectWorktrees: false, repositories: [] };
    }

    let api: unknown;
    try {
      api = await extension.activate();
    } catch {
      return { active: false, detectWorktrees: false, repositories: [] };
    }

    const gitApi =
      typeof (api as { getAPI?: unknown }).getAPI === 'function'
        ? (api as { getAPI(version: number): unknown }).getAPI(1)
        : undefined;
    const repositories = Array.isArray((gitApi as { repositories?: unknown }).repositories)
      ? ((gitApi as { repositories: Array<{ rootUri?: vscode.Uri }> }).repositories ?? [])
          .map(repository => repository.rootUri?.fsPath)
          .filter((value): value is string => typeof value === 'string')
      : [];

    return {
      active: extension.isActive,
      detectWorktrees: vscode.workspace
        .getConfiguration('git')
        .get<boolean>('detectWorktrees', true),
      repositories,
    };
  }
}
