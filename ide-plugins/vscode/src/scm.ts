/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import path from 'node:path';

import type {
  AgentHarborFsBranchInfo,
  ListSessionFilesResponse,
  Session,
  SessionFileMetadata,
} from '@agent-harbor/rest-client';
import * as vscode from 'vscode';

import { createDaemonClient, type AgentHarborDaemonClient } from './daemon-client.js';
import type { AgentHarborExtensionApi } from './extension.js';

const REFRESH_INTERVAL_MS = 1000;
const SOURCE_CONTROL_ID = 'agent-harbor';
const CHECKPOINT_COMMAND = 'agentHarbor.scm.checkpoint';
const OPEN_CHANGE_COMMAND = 'agentHarbor.scm.openChange';
const TEST_STATE_COMMAND = 'agentHarbor.test.scm.state';
const TEST_CACHED_STATE_COMMAND = 'agentHarbor.test.scm.cachedState';
const TEST_ACTIVE_STATE_COMMAND = 'agentHarbor.test.scm.activeState';
const TEST_QUICK_DIFF_COMMAND = 'agentHarbor.test.scm.quickDiff';
const TEST_SUBMIT_INPUT_COMMAND = 'agentHarbor.test.scm.submitInput';

interface TaskIdentity {
  id: string;
  title?: string;
}

interface FocusedScmState {
  task: TaskIdentity;
  sessionId: string;
  branchId: string;
  rootPath: string;
  rootUri: vscode.Uri;
  baseSnapshotId: string;
  baseContentId: string;
  snapshotId: string;
  snapshotContentId: string;
  resources: AgentHarborResourceState[];
}

interface AgentHarborResourceState extends vscode.SourceControlResourceState {
  metadata: SessionFileMetadata;
  branchId: string;
  originalUri: vscode.Uri;
}

interface SourceControlHandle {
  sourceControl: vscode.SourceControl;
  group: vscode.SourceControlResourceGroup;
  sessionId: string;
  rootPath: string;
  rootUri: string;
  branchId: string;
}

interface OpenChangeResource {
  resourceUri: vscode.Uri;
  originalUri: vscode.Uri;
  metadata: SessionFileMetadata;
}

interface CheckpointResponse {
  sessionId: string;
  branchId?: string;
  message: string;
  snapshot: {
    kind: string;
    id: string;
    contentId: string;
  };
  baseSnapshot?: {
    kind: string;
    id: string;
    contentId: string;
  };
  recorded: boolean;
}

export interface AgentHarborScmDiagnostics {
  active?: {
    taskId: string;
    taskTitle?: string;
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
  refresh?: RefreshDiagnostics;
  lastError?: string;
  lastCheckpoint?: CheckpointResponse;
}

interface RefreshDiagnostics {
  rootPath?: string;
  rootUri?: string;
  protocolBranchId?: string;
  sessionCount: number;
  workspaceSessionCount: number;
  candidateCount: number;
  fileSessionCount: number;
  skipped: Array<{
    sessionId: string;
    reason: string;
    branchId?: string;
    mountPath?: string;
  }>;
}

function serializeError(error: unknown): string {
  if (error instanceof Error) {
    return error.message;
  }
  return String(error);
}

interface WorkspaceContext {
  rootPath: string;
  rootUri: vscode.Uri;
  protocolBranchId?: string;
}

function decodePathSegments(value: string): string {
  return value
    .split('/')
    .filter(segment => segment.length > 0)
    .map(decodeURIComponent)
    .join('/');
}

function protocolBranchId(uri: vscode.Uri): string | undefined {
  if (uri.scheme !== 'agentharborfs' || decodeURIComponent(uri.authority) !== 'branches') {
    return undefined;
  }
  const [branchId] = decodePathSegments(uri.path).split('/').filter(Boolean);
  return branchId && branchId.length > 0 ? branchId : undefined;
}

function currentWorkspaceContext(): WorkspaceContext | undefined {
  const protocolFolder = vscode.workspace.workspaceFolders?.find(
    candidate => protocolBranchId(candidate.uri) !== undefined,
  );
  if (protocolFolder !== undefined) {
    const branchId = protocolBranchId(protocolFolder.uri);
    return {
      rootPath: protocolFolder.uri.toString(),
      rootUri: protocolFolder.uri,
      ...(branchId !== undefined ? { protocolBranchId: branchId } : {}),
    };
  }

  const folder = [...(vscode.workspace.workspaceFolders ?? [])]
    .reverse()
    .find(candidate => candidate.uri.scheme === 'file');
  return folder === undefined ? undefined : { rootPath: folder.uri.fsPath, rootUri: folder.uri };
}

function normalizePathForCompare(value: string): string {
  const normalized = path.resolve(value);
  return process.platform === 'win32' ? normalized.toLowerCase() : normalized;
}

function pathsEqual(left: string, right: string): boolean {
  return normalizePathForCompare(left) === normalizePathForCompare(right);
}

function workspaceMountPath(session: Session): string | undefined {
  const workspace = session.workspace as { mountPath?: string; mount_path?: string } | undefined;
  return workspace?.mountPath ?? workspace?.mount_path;
}

function sessionBranchId(session: Session): string | undefined {
  return (
    session.agentharborfsBranchId ??
    (session as Session & { agentharborfs_branch_id?: string }).agentharborfs_branch_id
  );
}

function newestAgentHarborFsBranch(
  branches: AgentHarborFsBranchInfo[],
): AgentHarborFsBranchInfo | undefined {
  return [...branches].sort((left, right) => {
    return (
      right.updatedAt.localeCompare(left.updatedAt) ||
      right.createdAt.localeCompare(left.createdAt) ||
      right.id.localeCompare(left.id)
    );
  })[0];
}

function sessionLabels(session: Session): Record<string, string> {
  const task = (session as Session & { task?: { labels?: Record<string, string> } }).task;
  return {
    ...(session.labels ?? {}),
    ...(task?.labels ?? {}),
  };
}

function sessionTaskId(session: Session): string | undefined {
  const labels = sessionLabels(session);
  return (
    labels['agentHarbor.taskId'] ??
    labels['agentHarborTaskId'] ??
    labels['taskId'] ??
    labels['task_id']
  );
}

function sessionTaskTitle(session: Session): string | undefined {
  const labels = sessionLabels(session);
  return (
    labels['agentHarbor.taskTitle'] ??
    labels['agentHarborTaskTitle'] ??
    labels['taskTitle'] ??
    labels['title']
  );
}

function taskIdentityForSession(session: Session, byId: Map<string, Session>): TaskIdentity {
  const seen = new Set<string>();
  let root = session;
  while (root.parentSessionIds?.length && !seen.has(root.id)) {
    seen.add(root.id);
    const parent = byId.get(root.parentSessionIds[0]!);
    if (!parent) {
      break;
    }
    root = parent;
  }

  const id = sessionTaskId(root) ?? sessionTaskId(session) ?? session.id;
  const title = sessionTaskTitle(root) ?? sessionTaskTitle(session);
  return title === undefined ? { id } : { id, title };
}

function relativePathFromUri(rootPath: string, uri: vscode.Uri): string | undefined {
  if (uri.scheme === 'agentharborfs') {
    const root = vscode.Uri.parse(rootPath);
    const rootBranchId = protocolBranchId(root);
    const uriBranchId = protocolBranchId(uri);
    if (rootBranchId === undefined || uriBranchId !== rootBranchId) {
      return undefined;
    }
    const [, ...rest] = decodePathSegments(uri.path).split('/').filter(Boolean);
    return rest.join('/');
  }
  if (uri.scheme !== 'file') {
    return undefined;
  }
  const relative = path.relative(rootPath, uri.fsPath);
  if (relative.startsWith('..') || path.isAbsolute(relative)) {
    return undefined;
  }
  return relative.split(path.sep).join('/');
}

function encodePathSegments(value: string): string {
  return value.split('/').map(encodeURIComponent).join('/');
}

function resourceUriForFile(
  context: WorkspaceContext,
  branchId: string,
  file: SessionFileMetadata,
): vscode.Uri {
  if (context.protocolBranchId === branchId) {
    return vscode.Uri.joinPath(context.rootUri, ...file.path.split('/').filter(Boolean));
  }
  return vscode.Uri.file(path.join(context.rootPath, file.path));
}

function originalResourceUri(
  branchId: string,
  sessionId: string,
  file: SessionFileMetadata,
): vscode.Uri {
  const query = new URLSearchParams({
    sessionId,
    snapshotId: file.baseSnapshot.id,
    contentId: file.baseSnapshot.contentId,
    path: file.oldPath ?? file.path,
  });
  return vscode.Uri.parse(
    `agentharborfs://branch-bases/${encodeURIComponent(branchId)}/${encodePathSegments(
      file.oldPath ?? file.path,
    )}?${query.toString()}`,
  );
}

function statusDescription(status: string): string {
  switch (status) {
    case 'added':
      return 'Added';
    case 'deleted':
      return 'Deleted';
    case 'renamed':
      return 'Renamed';
    case 'typeChanged':
      return 'Type changed';
    default:
      return 'Modified';
  }
}

async function postCheckpoint(
  client: AgentHarborDaemonClient,
  sessionId: string,
  message: string,
): Promise<CheckpointResponse> {
  const response = await fetch(
    `${client.apiBaseUrl}/sessions/${encodeURIComponent(sessionId)}/checkpoint`,
    {
      method: 'POST',
      headers: {
        Accept: 'application/json',
        'Content-Type': 'application/json',
      },
      body: JSON.stringify({ message }),
    },
  );
  if (!response.ok) {
    throw new Error(`checkpoint failed with HTTP ${response.status}: ${await response.text()}`);
  }
  return (await response.json()) as CheckpointResponse;
}

export class AgentHarborScmController implements vscode.Disposable {
  private readonly disposables: vscode.Disposable[] = [];
  private sourceControl: SourceControlHandle | undefined;
  private activeState: FocusedScmState | undefined;
  private refreshTimer: NodeJS.Timeout | undefined;
  private refreshInFlight: Promise<void> | undefined;
  private lastError: string | undefined;
  private lastCheckpoint: CheckpointResponse | undefined;
  private lastRefresh: RefreshDiagnostics | undefined;

  constructor(
    private readonly output: vscode.OutputChannel,
    private readonly daemonApi: Pick<
      AgentHarborExtensionApi,
      'getDiagnostics' | 'refreshDaemonStatus'
    >,
  ) {}

  start(): void {
    this.disposables.push(
      vscode.workspace.onDidChangeWorkspaceFolders(() => this.scheduleRefresh()),
      vscode.workspace.onDidOpenTextDocument(() => this.scheduleRefresh()),
      vscode.commands.registerCommand(CHECKPOINT_COMMAND, (sessionId?: string) =>
        this.checkpoint(sessionId),
      ),
      vscode.commands.registerCommand(OPEN_CHANGE_COMMAND, (resource?: AgentHarborResourceState) =>
        this.openChange(resource),
      ),
      vscode.commands.registerCommand(TEST_STATE_COMMAND, () => {
        this.scheduleRefresh();
        return this.diagnostics();
      }),
      vscode.commands.registerCommand(TEST_CACHED_STATE_COMMAND, () => this.diagnostics()),
      vscode.commands.registerCommand(TEST_ACTIVE_STATE_COMMAND, () => this.activeDiagnostics()),
      vscode.commands.registerCommand(TEST_QUICK_DIFF_COMMAND, (uri: string) =>
        this.quickDiffForTest(uri),
      ),
      vscode.commands.registerCommand(TEST_SUBMIT_INPUT_COMMAND, (message: string) =>
        this.submitInputForTest(message),
      ),
    );
    this.refreshTimer = setInterval(() => this.scheduleRefresh(), REFRESH_INTERVAL_MS);
    this.scheduleRefresh();
  }

  dispose(): void {
    if (this.refreshTimer) {
      clearInterval(this.refreshTimer);
      this.refreshTimer = undefined;
    }
    this.disposeSourceControl();
    for (const disposable of this.disposables.splice(0)) {
      disposable.dispose();
    }
  }

  diagnostics(): AgentHarborScmDiagnostics {
    const state = this.activeState;
    return {
      ...(state !== undefined
        ? {
            active: {
              taskId: state.task.id,
              ...(state.task.title !== undefined ? { taskTitle: state.task.title } : {}),
              sessionId: state.sessionId,
              branchId: state.branchId,
              rootPath: state.rootPath,
              baseSnapshotId: state.baseSnapshotId,
              baseContentId: state.baseContentId,
              snapshotId: state.snapshotId,
              snapshotContentId: state.snapshotContentId,
              resourceCount: state.resources.length,
              resources: state.resources.map(resource => ({
                path: resource.metadata.path,
                status: resource.metadata.status,
                branchId: resource.branchId,
                resourceUri: resource.resourceUri.toString(),
                originalUri: resource.originalUri.toString(),
                baseSnapshotId: resource.metadata.baseSnapshot.id,
                baseContentId: resource.metadata.baseSnapshot.contentId,
                snapshotId: resource.metadata.snapshot.id,
                snapshotContentId: resource.metadata.snapshot.contentId,
              })),
            },
          }
        : {}),
      ...(this.lastError !== undefined ? { lastError: this.lastError } : {}),
      ...(this.lastCheckpoint !== undefined ? { lastCheckpoint: this.lastCheckpoint } : {}),
      ...(this.lastRefresh !== undefined ? { refresh: this.lastRefresh } : {}),
    };
  }

  activeDiagnostics(): AgentHarborScmDiagnostics {
    const state = this.activeState;
    if (state === undefined) {
      return {};
    }
    return {
      active: {
        taskId: state.task.id,
        ...(state.task.title !== undefined ? { taskTitle: state.task.title } : {}),
        sessionId: state.sessionId,
        branchId: state.branchId,
        rootPath: state.rootPath,
        baseSnapshotId: state.baseSnapshotId,
        baseContentId: state.baseContentId,
        snapshotId: state.snapshotId,
        snapshotContentId: state.snapshotContentId,
        resourceCount: state.resources.length,
        resources: state.resources.map(resource => ({
          path: resource.metadata.path,
          status: resource.metadata.status,
          branchId: resource.branchId,
          resourceUri: resource.resourceUri.toString(),
          originalUri: resource.originalUri.toString(),
          baseSnapshotId: resource.metadata.baseSnapshot.id,
          baseContentId: resource.metadata.baseSnapshot.contentId,
          snapshotId: resource.metadata.snapshot.id,
          snapshotContentId: resource.metadata.snapshot.contentId,
        })),
      },
    };
  }

  private scheduleRefresh(): void {
    if (this.refreshInFlight) {
      return;
    }
    this.refreshInFlight = this.refresh().finally(() => {
      this.refreshInFlight = undefined;
    });
  }

  private async refreshNow(): Promise<void> {
    if (this.refreshInFlight) {
      await this.refreshInFlight;
      return;
    }
    this.refreshInFlight = this.refresh().finally(() => {
      this.refreshInFlight = undefined;
    });
    await this.refreshInFlight;
  }

  private async refresh(): Promise<void> {
    const context = currentWorkspaceContext();
    if (context === undefined) {
      this.lastRefresh = {
        sessionCount: 0,
        workspaceSessionCount: 0,
        candidateCount: 0,
        fileSessionCount: 0,
        skipped: [{ sessionId: '', reason: 'no-workspace-root' }],
      };
      this.activeState = undefined;
      this.disposeSourceControl();
      return;
    }

    try {
      const client = await this.daemonClient();
      const nextState = await this.resolveFocusedState(client, context);
      this.lastError = undefined;
      if (nextState === undefined) {
        this.activeState = undefined;
        this.disposeSourceControl();
        return;
      }
      this.activeState = nextState;
      this.applyState(nextState);
    } catch (error) {
      this.lastError = serializeError(error);
      this.output.appendLine(`Agent Harbor SCM refresh failed: ${this.lastError}`);
    }
  }

  private async resolveFocusedState(
    client: AgentHarborDaemonClient,
    context: WorkspaceContext,
  ): Promise<FocusedScmState | undefined> {
    const { rootPath } = context;
    const sessionsResponse = await client.rest.listSessions({ perPage: 100 });
    const sessions = sessionsResponse.items;
    const byId = new Map(sessions.map(session => [session.id, session]));
    const skipped: RefreshDiagnostics['skipped'] = [];
    const workspaceSessions =
      context.protocolBranchId === undefined
        ? sessions.filter(session => {
            const mountPath = workspaceMountPath(session);
            return mountPath !== undefined && pathsEqual(mountPath, rootPath);
          })
        : sessions.filter(session => sessionBranchId(session) === context.protocolBranchId);
    const scopedSessions = workspaceSessions.length > 0 ? workspaceSessions : sessions;

    const states: FocusedScmState[] = [];
    let candidateCount = 0;
    for (const session of scopedSessions) {
      const branchId = await this.resolveSessionBranchId(client, session, context);
      if (context.protocolBranchId !== undefined && branchId !== context.protocolBranchId) {
        skipped.push({
          sessionId: session.id,
          ...(branchId !== undefined ? { branchId } : {}),
          reason: 'different-protocol-branch',
        });
        continue;
      }
      if (branchId === undefined) {
        const mountPath = workspaceMountPath(session);
        skipped.push({
          sessionId: session.id,
          reason: 'missing-branch-id',
          ...(mountPath !== undefined ? { mountPath } : {}),
        });
        continue;
      }
      candidateCount += 1;
      let files: ListSessionFilesResponse;
      try {
        files = await client.rest.listSessionFiles(session.id, { perPage: 100 });
      } catch (error) {
        const mountPath = workspaceMountPath(session);
        skipped.push({
          sessionId: session.id,
          branchId,
          ...(mountPath !== undefined ? { mountPath } : {}),
          reason: `list-files-failed: ${serializeError(error)}`,
        });
        continue;
      }
      if (files.items.length === 0) {
        const mountPath = workspaceMountPath(session);
        skipped.push({
          sessionId: session.id,
          branchId,
          ...(mountPath !== undefined ? { mountPath } : {}),
          reason: 'no-files',
        });
        continue;
      }

      const task = taskIdentityForSession(session, byId);
      const resources = files.items.map(file => {
        const resourceUri = resourceUriForFile(context, branchId, file);
        const originalUri = originalResourceUri(branchId, session.id, file);
        return {
          resourceUri,
          originalUri,
          metadata: file,
          branchId,
          contextValue: `agentHarbor.${file.status}`,
          decorations: {
            strikeThrough: file.status === 'deleted',
            faded: file.status === 'deleted',
            tooltip: `${statusDescription(file.status)} in Agent Harbor branch ${branchId}`,
          },
          command: {
            command: OPEN_CHANGE_COMMAND,
            title: 'Open Agent Harbor Change',
            arguments: [{ resourceUri, originalUri, metadata: file } satisfies OpenChangeResource],
          },
        } satisfies AgentHarborResourceState;
      });

      states.push({
        task,
        sessionId: session.id,
        branchId,
        rootPath,
        rootUri: context.rootUri,
        baseSnapshotId: files.baseSnapshot.id,
        baseContentId: files.baseSnapshot.contentId,
        snapshotId: files.snapshot.id,
        snapshotContentId: files.snapshot.contentId,
        resources,
      });
    }

    this.lastRefresh = {
      rootPath,
      rootUri: context.rootUri.toString(),
      ...(context.protocolBranchId !== undefined
        ? { protocolBranchId: context.protocolBranchId }
        : {}),
      sessionCount: sessions.length,
      workspaceSessionCount: workspaceSessions.length,
      candidateCount,
      fileSessionCount: states.length,
      skipped,
    };

    states.sort((left, right) => {
      const leftTime = byId.get(left.sessionId)?.createdAt ?? '';
      const rightTime = byId.get(right.sessionId)?.createdAt ?? '';
      return rightTime.localeCompare(leftTime) || right.sessionId.localeCompare(left.sessionId);
    });
    return states[0];
  }

  private async resolveSessionBranchId(
    client: AgentHarborDaemonClient,
    session: Session,
    context: WorkspaceContext,
  ): Promise<string | undefined> {
    const summaryBranchId = sessionBranchId(session);
    if (summaryBranchId !== undefined) {
      return summaryBranchId;
    }
    const sessionBranches = await client.rest.listAgentHarborFsBranches({ sessionId: session.id });
    const sessionBranch = newestAgentHarborFsBranch(sessionBranches.branches);
    if (sessionBranch !== undefined) {
      return sessionBranch.id;
    }
    if (context.protocolBranchId !== undefined) {
      return context.protocolBranchId;
    }
    const workspaceBranches = await client.rest.listAgentHarborFsBranches({
      workspacePath: context.rootPath,
    });
    return newestAgentHarborFsBranch(workspaceBranches.branches)?.id;
  }

  private applyState(state: FocusedScmState): void {
    const label = `Agent Harbor: ${state.task.id}`;
    if (
      this.sourceControl === undefined ||
      this.sourceControl.sessionId !== state.sessionId ||
      this.sourceControl.rootPath !== state.rootPath ||
      this.sourceControl.rootUri !== state.rootUri.toString() ||
      this.sourceControl.branchId !== state.branchId
    ) {
      this.disposeSourceControl();
      const sourceControl = vscode.scm.createSourceControl(
        `${SOURCE_CONTROL_ID}.${state.task.id}`,
        label,
        state.rootUri,
      );
      sourceControl.inputBox.placeholder = 'Checkpoint message';
      sourceControl.inputBox.visible = true;
      sourceControl.inputBox.enabled = true;
      sourceControl.acceptInputCommand = {
        command: CHECKPOINT_COMMAND,
        title: 'Checkpoint Agent Harbor Changes',
        arguments: [state.sessionId],
      };
      sourceControl.quickDiffProvider = {
        provideOriginalResource: uri => this.provideOriginalResource(uri),
      };
      const group = sourceControl.createResourceGroup('agent-harbor-changes', label);
      group.hideWhenEmpty = false;
      group.contextValue = 'agentHarbor';
      this.sourceControl = {
        sourceControl,
        group,
        sessionId: state.sessionId,
        rootPath: state.rootPath,
        rootUri: state.rootUri.toString(),
        branchId: state.branchId,
      };
    }

    this.sourceControl.sourceControl.count = state.resources.length;
    this.sourceControl.group.label = label;
    this.sourceControl.group.resourceStates = state.resources;
  }

  private provideOriginalResource(uri: vscode.Uri): vscode.Uri | undefined {
    const state = this.activeState;
    if (state === undefined) {
      return undefined;
    }
    const relative = relativePathFromUri(state.rootPath, uri);
    if (relative === undefined) {
      return undefined;
    }
    return state.resources.find(resource => resource.metadata.path === relative)?.originalUri;
  }

  private async quickDiffForTest(uri: string): Promise<string | undefined> {
    return this.provideOriginalResource(vscode.Uri.parse(uri))?.toString();
  }

  private async submitInputForTest(message: string): Promise<void> {
    const handle = this.sourceControl;
    if (handle === undefined) {
      throw new Error('Agent Harbor SCM source control is not active');
    }
    handle.sourceControl.inputBox.value = message;
    const acceptInputCommand = handle.sourceControl.acceptInputCommand;
    if (acceptInputCommand === undefined) {
      throw new Error('Agent Harbor SCM input does not have an accept command');
    }
    await vscode.commands.executeCommand(
      acceptInputCommand.command,
      ...(acceptInputCommand.arguments ?? []),
    );
  }

  private async openChange(resource?: OpenChangeResource): Promise<void> {
    if (resource === undefined) {
      return;
    }
    await vscode.commands.executeCommand(
      'vscode.diff',
      resource.originalUri,
      resource.resourceUri,
      `Agent Harbor: ${resource.metadata.path}`,
    );
  }

  private async checkpoint(sessionId?: string): Promise<void> {
    const handle = this.sourceControl;
    if (handle === undefined || (sessionId !== undefined && handle.sessionId !== sessionId)) {
      return;
    }
    const message = handle.sourceControl.inputBox.value.trim();
    if (!message) {
      void vscode.window.showWarningMessage('Enter a checkpoint message before submitting.');
      return;
    }

    try {
      handle.sourceControl.inputBox.enabled = false;
      const client = await this.daemonClient();
      this.lastCheckpoint = await postCheckpoint(client, handle.sessionId, message);
      handle.sourceControl.inputBox.value = '';
      await this.refresh();
    } catch (error) {
      const serialized = serializeError(error);
      this.lastError = serialized;
      this.output.appendLine(`Agent Harbor checkpoint failed: ${serialized}`);
      void vscode.window.showErrorMessage(`Agent Harbor checkpoint failed: ${serialized}`);
    } finally {
      handle.sourceControl.inputBox.enabled = true;
    }
  }

  private disposeSourceControl(): void {
    this.sourceControl?.group.dispose();
    this.sourceControl?.sourceControl.dispose();
    this.sourceControl = undefined;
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
