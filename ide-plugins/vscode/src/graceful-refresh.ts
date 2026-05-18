/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import path from 'node:path';
import { randomUUID } from 'node:crypto';
import fs from 'node:fs';

import type {
  ApiClient,
  EditorChangeManifestEntry,
  SandboxRetargetResponse,
  SandboxRetargetStatus,
} from '@agent-harbor/rest-client';
import * as vscode from 'vscode';

import { createDaemonClient, type AgentHarborDaemonClient } from './daemon-client.js';
import { writeE2eEvidenceSync } from './e2e-evidence.js';
import type { AgentHarborExtensionApi } from './extension.js';
import type { FocusOrOpenTaskBranchRequest } from './window-broker.js';

const TEST_STATE_COMMAND = 'agentHarbor.test.liveRetarget.state';
const TEST_FOCUS_COMMAND = 'agentHarbor.test.liveRetarget.focusTaskBranch';
const TEST_LSP_RESTART_COMMAND = 'agentHarbor.test.liveRetarget.fakeLspRestart';
const TEST_RESET_COMMAND = 'agentHarbor.test.liveRetarget.reset';

type DirtyBufferPolicy = 'stash' | 'discard' | 'keep' | 'prompt';
type LiveRetargetAction =
  | 'initialized-current-task'
  | 'retargeted'
  | 'fallback-rerooted-workspace'
  | 'macos-model-a-fallback';

interface CurrentTaskFocus {
  taskId: string;
  branchPath: string;
  branchId: string;
}

export interface DirtyBufferStashEvidence {
  taskId: string;
  editorPid: number;
  relativePath: string;
  sizeBytes: number;
  stored: boolean;
  basename?: string;
}

export interface SyntheticWatcherEvent {
  uri: string;
  path: string;
  kind: EditorChangeManifestEntry['kind'];
  type: vscode.FileChangeType;
}

export interface LspRestartEvidence {
  command: string;
  ok: boolean;
  error?: string;
}

export interface GracefulRefreshResult {
  action: LiveRetargetAction;
  taskId?: string;
  fromTaskId?: string;
  fromBranchPath?: string;
  fromBranchId?: string;
  toTaskId?: string;
  toBranchPath: string;
  toBranchId?: string;
  retargetStatus?: SandboxRetargetStatus;
  retargeted: boolean;
  osRetargetProven: boolean;
  fallbackRerootedWorkspace: boolean;
  windowReloaded: false;
  manifestChanges: EditorChangeManifestEntry[];
  syntheticWatcherEvents: SyntheticWatcherEvent[];
  dirtyBuffersStashed: DirtyBufferStashEvidence[];
  lspRestarts: LspRestartEvidence[];
  gitRefresh: LspRestartEvidence;
  filesExplorerRefresh: LspRestartEvidence;
}

export interface GracefulRefreshDiagnostics {
  activationId: string;
  platform: NodeJS.Platform;
  editorPid: number;
  current?: CurrentTaskFocus;
  lastDecision?: GracefulRefreshResult;
  osRetargetProven: boolean;
  fallbackRerootedWorkspace: boolean;
  retargetCallCount: number;
  workspaceFolderEvents: number;
  fakeLspRestartCount: number;
}

function serializeError(error: unknown): string {
  if (error instanceof Error) {
    return error.message;
  }
  return String(error);
}

function normalizePathForCompare(value: string): string {
  const normalized = path.resolve(value);
  return process.platform === 'win32' ? normalized.toLowerCase() : normalized;
}

function pathsEqual(left: string, right: string): boolean {
  return normalizePathForCompare(left) === normalizePathForCompare(right);
}

function isUnderRoot(filePath: string, rootPath: string): boolean {
  const relative = path.relative(rootPath, filePath);
  return (
    relative === '' || (!!relative && !relative.startsWith('..') && !path.isAbsolute(relative))
  );
}

function relativeWorkspacePath(rootPath: string, filePath: string): string {
  return path.relative(rootPath, filePath).split(path.sep).join('/');
}

function firstWorkspaceFolderPath(): string | undefined {
  return vscode.workspace.workspaceFolders?.find(folder => folder.uri.scheme === 'file')?.uri
    .fsPath;
}

function workspaceFolderForPath(branchPath: string): vscode.WorkspaceFolder | undefined {
  return vscode.workspace.workspaceFolders?.find(
    folder => folder.uri.scheme === 'file' && pathsEqual(folder.uri.fsPath, branchPath),
  );
}

function configuredDirtyPolicy(): DirtyBufferPolicy {
  return vscode.workspace
    .getConfiguration('agentHarbor')
    .get<DirtyBufferPolicy>('liveRetarget.dirtyBufferPolicy', 'stash');
}

function configuredLspRestartCommands(): string[] {
  return vscode.workspace
    .getConfiguration('agentHarbor')
    .get<string[]>('lsp.restartCommands', [])
    .filter(command => command.trim().length > 0);
}

function changeTypeFor(kind: EditorChangeManifestEntry['kind']): vscode.FileChangeType {
  switch (kind) {
    case 'added':
      return vscode.FileChangeType.Created;
    case 'deleted':
      return vscode.FileChangeType.Deleted;
    case 'modified':
    case 'tree-replaced':
      return vscode.FileChangeType.Changed;
    default:
      return vscode.FileChangeType.Changed;
  }
}

async function withTimeout<T>(
  operation: PromiseLike<T>,
  timeoutMs: number,
  label: string,
): Promise<T> {
  let timeout: ReturnType<typeof setTimeout> | undefined;
  try {
    return await Promise.race([
      operation,
      new Promise<never>((_, reject) => {
        timeout = setTimeout(() => reject(new Error(`${label} timed out`)), timeoutMs);
      }),
    ]);
  } finally {
    if (timeout !== undefined) {
      clearTimeout(timeout);
    }
  }
}

export class GracefulRefreshVM implements vscode.Disposable {
  private readonly activationId = randomUUID();
  private readonly disposables: vscode.Disposable[] = [];
  private current: CurrentTaskFocus | undefined;
  private lastDecision: GracefulRefreshResult | undefined;
  private retargetCallCount = 0;
  private workspaceFolderEvents = 0;
  private fakeLspRestartCount = 0;

  constructor(
    private readonly output: vscode.OutputChannel,
    private readonly daemonApi: Pick<
      AgentHarborExtensionApi,
      'getDiagnostics' | 'refreshDaemonStatus'
    >,
  ) {}

  start(): void {
    this.disposables.push(
      vscode.workspace.onDidChangeWorkspaceFolders(() => {
        this.workspaceFolderEvents += 1;
      }),
      vscode.commands.registerCommand(TEST_STATE_COMMAND, () => this.diagnostics()),
      vscode.commands.registerCommand(TEST_FOCUS_COMMAND, (request: FocusOrOpenTaskBranchRequest) =>
        this.focusTaskBranch(request),
      ),
      vscode.commands.registerCommand(TEST_RESET_COMMAND, () => this.resetTestState()),
      vscode.commands.registerCommand(TEST_LSP_RESTART_COMMAND, () => {
        this.fakeLspRestartCount += 1;
        return { restarted: true, count: this.fakeLspRestartCount };
      }),
    );
  }

  dispose(): void {
    for (const disposable of this.disposables.splice(0)) {
      disposable.dispose();
    }
  }

  diagnostics(): GracefulRefreshDiagnostics {
    return {
      activationId: this.activationId,
      platform: process.platform,
      editorPid: process.pid,
      ...(this.current !== undefined ? { current: this.current } : {}),
      ...(this.lastDecision !== undefined ? { lastDecision: this.lastDecision } : {}),
      osRetargetProven: this.lastDecision?.osRetargetProven === true,
      fallbackRerootedWorkspace: this.lastDecision?.fallbackRerootedWorkspace === true,
      retargetCallCount: this.retargetCallCount,
      workspaceFolderEvents: this.workspaceFolderEvents,
      fakeLspRestartCount: this.fakeLspRestartCount,
    };
  }

  resetTestState(): GracefulRefreshDiagnostics {
    this.current = undefined;
    this.lastDecision = undefined;
    this.retargetCallCount = 0;
    this.workspaceFolderEvents = 0;
    this.fakeLspRestartCount = 0;
    const diagnostics = this.diagnostics();
    writeE2eEvidenceSync('live-retarget-reset', {
      kind: 'live-retarget-reset',
      diagnostics,
    });
    return diagnostics;
  }

  recordMacModelAFallback(request: FocusOrOpenTaskBranchRequest): GracefulRefreshResult {
    const result: GracefulRefreshResult = {
      action: 'macos-model-a-fallback',
      ...(request.taskId !== undefined ? { taskId: request.taskId, toTaskId: request.taskId } : {}),
      ...(this.current !== undefined
        ? {
            fromTaskId: this.current.taskId,
            fromBranchPath: this.current.branchPath,
            fromBranchId: this.current.branchId,
          }
        : {}),
      toBranchPath: request.branchPath,
      ...(request.branchId !== undefined ? { toBranchId: request.branchId } : {}),
      retargeted: false,
      osRetargetProven: false,
      fallbackRerootedWorkspace: false,
      windowReloaded: false,
      manifestChanges: [],
      syntheticWatcherEvents: [],
      dirtyBuffersStashed: [],
      lspRestarts: [],
      gitRefresh: { command: 'git.refresh', ok: false, error: 'macOS Model B is unsupported' },
      filesExplorerRefresh: {
        command: 'workbench.files.action.refreshFilesExplorer',
        ok: false,
        error: 'macOS Model B is unsupported',
      },
    };
    this.lastDecision = result;
    return result;
  }

  async focusTaskBranch(request: FocusOrOpenTaskBranchRequest): Promise<GracefulRefreshResult> {
    writeE2eEvidenceSync('live-retarget-focus-called', {
      kind: 'live-retarget-focus-called',
      taskId: request.taskId,
      branchId: request.branchId,
      branchPath: request.branchPath,
      configuredWorkspaceMode: vscode.workspace
        .getConfiguration('agentHarbor')
        .get<string>('workspaceMode', 'window-per-task'),
      retargetCallCount: this.retargetCallCount,
    });

    if (process.platform === 'darwin') {
      return this.recordMacModelAFallback(request);
    }

    const taskId = request.taskId?.trim();
    if (!taskId) {
      throw new Error('single-window-live-retarget requires taskId');
    }
    const branchPath = request.branchPath.trim();
    if (!branchPath) {
      throw new Error('single-window-live-retarget requires branchPath');
    }

    const client = await this.daemonClient();
    const toBranchId = request.branchId ?? (await this.resolveTaskBranchId(client.rest, taskId));
    if (
      this.current !== undefined &&
      workspaceFolderForPath(this.current.branchPath) === undefined
    ) {
      this.current = undefined;
    }
    const previous = this.current ?? (await this.currentFromWorkspace(client.rest));

    if (previous === undefined || pathsEqual(previous.branchPath, branchPath)) {
      await this.ensureWorkspaceRoot(branchPath);
      const current = { taskId, branchPath, branchId: toBranchId };
      this.current = current;
      const result: GracefulRefreshResult = {
        action: 'initialized-current-task',
        taskId,
        toTaskId: taskId,
        toBranchPath: branchPath,
        toBranchId,
        retargeted: false,
        osRetargetProven: false,
        fallbackRerootedWorkspace: false,
        windowReloaded: false,
        manifestChanges: [],
        syntheticWatcherEvents: [],
        dirtyBuffersStashed: [],
        lspRestarts: [],
        gitRefresh: { command: 'git.refresh', ok: false, error: 'initial focus only' },
        filesExplorerRefresh: {
          command: 'workbench.files.action.refreshFilesExplorer',
          ok: false,
          error: 'initial focus only',
        },
      };
      this.lastDecision = result;
      return result;
    }

    const dirtyBuffersStashed = await this.prepareDirtyBuffers(client.rest, previous);
    await this.closeEditorTabsUnder(previous.branchPath);

    this.retargetCallCount += 1;
    writeE2eEvidenceSync('sandbox-retarget-call', {
      kind: 'sandbox-retarget-call',
      taskId,
      fromTaskId: previous.taskId,
      fromBranchId: previous.branchId,
      toBranchId,
      editorPid: process.pid,
      retargetCallCount: this.retargetCallCount,
    });
    const retarget = await client.rest.sandboxRetarget(taskId, {
      editor_pid: process.pid,
      current_branch_id: previous.branchId,
    });
    const retargeted = retarget.retargeted === true;
    const targetRoot = retargeted ? previous.branchPath : branchPath;
    const fallbackRerootedWorkspace = retargeted ? false : await this.rerootWorkspace(branchPath);

    const syntheticWatcherEvents = this.syntheticWatcherEvents(retarget, targetRoot);
    await this.reopenManifestDocuments(retarget.changes, targetRoot);
    const filesExplorerRefresh = await this.executeBestEffort(
      'workbench.files.action.refreshFilesExplorer',
    );
    const gitRefresh = await this.refreshGitBestEffort();
    const lspRestarts = await this.restartConfiguredLsps();

    const current = { taskId, branchPath: targetRoot, branchId: toBranchId };
    this.current = current;
    const result: GracefulRefreshResult = {
      action: retargeted ? 'retargeted' : 'fallback-rerooted-workspace',
      taskId,
      fromTaskId: previous.taskId,
      fromBranchPath: previous.branchPath,
      fromBranchId: previous.branchId,
      toTaskId: taskId,
      toBranchPath: targetRoot,
      toBranchId,
      retargetStatus: retarget.retarget_status,
      retargeted,
      osRetargetProven: retargeted,
      fallbackRerootedWorkspace,
      windowReloaded: false,
      manifestChanges: retarget.changes,
      syntheticWatcherEvents,
      dirtyBuffersStashed,
      lspRestarts,
      gitRefresh,
      filesExplorerRefresh,
    };
    this.lastDecision = result;
    return result;
  }

  private async currentFromWorkspace(rest: ApiClient): Promise<CurrentTaskFocus | undefined> {
    const root = firstWorkspaceFolderPath();
    if (root === undefined) {
      return undefined;
    }
    try {
      const sessions = await rest.listSessions();
      const items = Array.isArray((sessions as { items?: unknown[] }).items)
        ? (sessions as { items: unknown[] }).items
        : [];
      for (const item of items) {
        const session = item as {
          id?: string;
          taskId?: string;
          task_id?: string;
          agentfsBranchId?: string;
          agentfs_branch_id?: string;
          workspace?: { mountPath?: string; mount_path?: string };
          workspacePath?: string;
          workspace_path?: string;
        };
        const sessionRoot =
          session.workspace?.mountPath ??
          session.workspace?.mount_path ??
          session.workspacePath ??
          session.workspace_path;
        const branchId = session.agentfsBranchId ?? session.agentfs_branch_id;
        const taskId = session.taskId ?? session.task_id ?? session.id;
        if (sessionRoot && branchId && taskId && pathsEqual(sessionRoot, root)) {
          return { taskId, branchPath: root, branchId };
        }
      }
    } catch (error) {
      this.output.appendLine(
        `Agent Harbor live retarget could not infer current task from sessions: ${serializeError(
          error,
        )}`,
      );
    }
    return undefined;
  }

  private async resolveTaskBranchId(rest: ApiClient, taskId: string): Promise<string> {
    const taskSessions = await rest.getTaskSessions(taskId);
    const candidates: Array<{ id: string; updatedAt: string; createdAt: string }> = [];
    for (const session of taskSessions.sessions) {
      if (session.agentfsBranchId !== undefined) {
        const branch = await rest.getAgentFsBranch(session.agentfsBranchId);
        candidates.push({
          id: branch.id,
          updatedAt: branch.updatedAt,
          createdAt: branch.createdAt,
        });
      }
      const branches = await rest.listAgentFsBranches({ sessionId: session.id });
      for (const branch of branches.branches) {
        candidates.push({
          id: branch.id,
          updatedAt: branch.updatedAt,
          createdAt: branch.createdAt,
        });
      }
    }

    candidates.sort((left, right) => {
      const updated = right.updatedAt.localeCompare(left.updatedAt);
      if (updated !== 0) {
        return updated;
      }
      const created = right.createdAt.localeCompare(left.createdAt);
      return created !== 0 ? created : right.id.localeCompare(left.id);
    });
    const selected = candidates[0];
    if (selected === undefined) {
      throw new Error(`Task ${taskId} does not have an AgentFS branch for live retarget`);
    }
    return selected.id;
  }

  private async prepareDirtyBuffers(
    rest: ApiClient,
    previous: CurrentTaskFocus,
  ): Promise<DirtyBufferStashEvidence[]> {
    const policy = configuredDirtyPolicy();
    const evidence: DirtyBufferStashEvidence[] = [];
    if (policy === 'keep') {
      return evidence;
    }

    for (const document of vscode.workspace.textDocuments) {
      if (document.uri.scheme !== 'file' || !document.isDirty) {
        continue;
      }
      if (!isUnderRoot(document.uri.fsPath, previous.branchPath)) {
        continue;
      }
      const relativePath = relativeWorkspacePath(previous.branchPath, document.uri.fsPath);
      if (policy === 'stash' || policy === 'prompt') {
        const bytes = Buffer.from(document.getText(), 'utf8');
        const response = await rest.stashSessionBuffer(
          previous.taskId,
          process.pid,
          relativePath,
          bytes,
        );
        evidence.push({
          taskId: response.task_id,
          editorPid: response.editor_pid,
          relativePath,
          sizeBytes: response.size_bytes,
          stored: response.stored,
          basename: response.basename,
        });
      }
    }
    return evidence;
  }

  private async closeEditorTabsUnder(rootPath: string): Promise<void> {
    for (const document of vscode.workspace.textDocuments) {
      if (document.uri.scheme !== 'file' || !isUnderRoot(document.uri.fsPath, rootPath)) {
        continue;
      }
      if (document.isDirty) {
        await this.revertAndCloseDocument(document);
      }
    }

    for (const group of vscode.window.tabGroups.all) {
      for (const tab of group.tabs) {
        const input = tab.input as { uri?: vscode.Uri };
        const uri = input.uri;
        if (uri?.scheme === 'file' && isUnderRoot(uri.fsPath, rootPath)) {
          try {
            await vscode.window.tabGroups.close(tab, true);
          } catch (error) {
            this.output.appendLine(
              `Agent Harbor live retarget could not close ${uri.fsPath}: ${serializeError(error)}`,
            );
          }
        }
      }
    }
  }

  private async revertAndCloseDocument(document: vscode.TextDocument): Promise<void> {
    try {
      await vscode.window.showTextDocument(document.uri, { preview: false, preserveFocus: true });
      try {
        await withTimeout(
          vscode.commands.executeCommand('workbench.action.revertAndCloseActiveEditor'),
          2000,
          `revert and close ${document.uri.fsPath}`,
        );
        return;
      } catch (error) {
        this.output.appendLine(
          `Agent Harbor live retarget revert-and-close fallback for ${
            document.uri.fsPath
          }: ${serializeError(error)}`,
        );
      }
      await withTimeout(
        vscode.commands.executeCommand('workbench.action.files.revert'),
        2000,
        `revert ${document.uri.fsPath}`,
      );
      await withTimeout(
        vscode.commands.executeCommand('workbench.action.closeActiveEditor'),
        2000,
        `close ${document.uri.fsPath}`,
      );
    } catch (error) {
      this.output.appendLine(
        `Agent Harbor live retarget could not revert ${document.uri.fsPath}: ${serializeError(
          error,
        )}`,
      );
    }
  }

  private async ensureWorkspaceRoot(branchPath: string): Promise<void> {
    const folders = vscode.workspace.workspaceFolders ?? [];
    if (
      folders.some(
        folder => folder.uri.scheme === 'file' && pathsEqual(folder.uri.fsPath, branchPath),
      )
    ) {
      return;
    }
    const count = folders.length;
    if (!vscode.workspace.updateWorkspaceFolders(0, count, { uri: vscode.Uri.file(branchPath) })) {
      throw new Error(`Failed to set live-retarget workspace folder: ${branchPath}`);
    }
  }

  private async rerootWorkspace(branchPath: string): Promise<boolean> {
    const count = vscode.workspace.workspaceFolders?.length ?? 0;
    const beforeEvents = this.workspaceFolderEvents;
    const changed = vscode.workspace.updateWorkspaceFolders(0, count, {
      uri: vscode.Uri.file(branchPath),
      name: path.basename(branchPath),
    });
    if (!changed) {
      throw new Error(`Failed to reroot workspace folder to live-retarget fallback: ${branchPath}`);
    }
    await this.waitForWorkspaceFolder(branchPath);
    return (
      this.workspaceFolderEvents > beforeEvents || workspaceFolderForPath(branchPath) !== undefined
    );
  }

  private async waitForWorkspaceFolder(branchPath: string): Promise<void> {
    if (workspaceFolderForPath(branchPath) !== undefined) {
      return;
    }
    await new Promise<void>((resolve, reject) => {
      const timeout = setTimeout(() => {
        subscription.dispose();
        reject(new Error(`Workspace folder did not reroot to: ${branchPath}`));
      }, 5000);
      const subscription = vscode.workspace.onDidChangeWorkspaceFolders(() => {
        if (workspaceFolderForPath(branchPath) === undefined) {
          return;
        }
        clearTimeout(timeout);
        subscription.dispose();
        resolve();
      });
    });
  }

  private syntheticWatcherEvents(
    retarget: SandboxRetargetResponse,
    targetRoot: string,
  ): SyntheticWatcherEvent[] {
    return retarget.changes.map(change => {
      const uri = vscode.Uri.file(path.join(targetRoot, change.path));
      return {
        uri: uri.toString(),
        path: change.path,
        kind: change.kind,
        type: changeTypeFor(change.kind),
      };
    });
  }

  private async reopenManifestDocuments(
    changes: EditorChangeManifestEntry[],
    targetRoot: string,
  ): Promise<void> {
    for (const change of changes) {
      if (change.kind === 'deleted') {
        continue;
      }
      const uri = vscode.Uri.file(path.join(targetRoot, change.path));
      try {
        const document = await vscode.workspace.openTextDocument(uri);
        await vscode.window.showTextDocument(document, { preview: false, preserveFocus: true });
      } catch (error) {
        this.output.appendLine(
          `Agent Harbor live retarget could not reopen ${uri.fsPath}: ${serializeError(error)}`,
        );
      }
    }
  }

  private async restartConfiguredLsps(): Promise<LspRestartEvidence[]> {
    const results: LspRestartEvidence[] = [];
    for (const command of configuredLspRestartCommands()) {
      results.push(await this.executeBestEffort(command));
    }
    return results;
  }

  private async executeBestEffort(command: string): Promise<LspRestartEvidence> {
    try {
      await vscode.commands.executeCommand(command);
      return { command, ok: true };
    } catch (error) {
      return { command, ok: false, error: serializeError(error) };
    }
  }

  private async refreshGitBestEffort(): Promise<LspRestartEvidence> {
    const command = 'git.refresh';
    const commands = await vscode.commands.getCommands(true);
    if (!commands.includes(command)) {
      return { command, ok: false, error: 'git.refresh command is not registered' };
    }
    if (findExecutableOnPath(process.platform === 'win32' ? 'git.exe' : 'git') === undefined) {
      return { command, ok: false, error: 'git executable is not available on PATH' };
    }
    return this.executeBestEffort(command);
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

function findExecutableOnPath(binary: string): string | undefined {
  const pathEnv = process.env['PATH'] ?? '';
  const suffixes =
    process.platform === 'win32' && !/\.[^\\/]+$/.test(binary)
      ? (process.env['PATHEXT'] ?? '.EXE;.CMD;.BAT').split(';').filter(suffix => suffix.length > 0)
      : [''];
  for (const dir of pathEnv.split(path.delimiter)) {
    for (const suffix of suffixes) {
      const candidate = path.join(dir, `${binary}${suffix}`);
      try {
        fs.accessSync(candidate, fs.constants.X_OK);
        return candidate;
      } catch {
        // Keep searching PATH.
      }
    }
  }
  return undefined;
}
