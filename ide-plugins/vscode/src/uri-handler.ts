/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import type {
  AgentFsBranchInfo,
  SnapshotMetadata,
  TaskSessionInfo,
} from '@agent-harbor/rest-client';
import * as vscode from 'vscode';

import { createDaemonClient, type AgentHarborDaemonClient } from './daemon-client.js';
import type { AgentHarborExtensionApi } from './extension.js';
import type { AgentHarborSidebarProvider } from './webview-host.js';
import type { EditorWindowBroker } from './window-broker.js';

type AhUriRoute =
  | { kind: 'task'; taskId: string }
  | { kind: 'fs-branch'; branchId: string }
  | { kind: 'fs-snapshot'; snapshotId: string };

export interface AhUriOpenResult {
  route: AhUriRoute;
  rootPath?: string;
  branchId?: string;
  snapshotId?: string;
  sessionId?: string;
}

function isNonEmptySegment(value: string | undefined, label: string): string {
  if (value === undefined || value.trim().length === 0) {
    throw new Error(`agent-harbor URI is missing ${label}`);
  }
  if (value.includes('/') || value.includes('\\')) {
    throw new Error(`agent-harbor URI ${label} must be a single path segment`);
  }
  return value;
}

function parseAgentHarborUri(value: string): AhUriRoute {
  let url: URL;
  try {
    url = new URL(value);
  } catch (error) {
    throw new Error(`invalid agent-harbor URI: ${String(error)}`);
  }

  if (url.protocol !== 'agent-harbor:') {
    throw new Error(`unsupported URI scheme: ${url.protocol.replace(/:$/, '')}`);
  }
  if (url.username || url.password) {
    throw new Error('agent-harbor URI credentials are not supported');
  }

  const query = url.searchParams;
  if (query.has('host') || query.has('token')) {
    throw new Error('cross-machine agent-harbor host/token URLs are not supported locally');
  }

  const parts = [url.hostname, ...url.pathname.split('/').filter(Boolean)].map(decodeURIComponent);
  const [resource, first, second, ...extra] = parts;
  if (extra.length > 0) {
    throw new Error(`unsupported agent-harbor URI path: ${parts.join('/')}`);
  }

  if (resource === 'task') {
    return { kind: 'task', taskId: isNonEmptySegment(first, 'task id') };
  }
  if (resource === 'fs' && first === 'branch') {
    return { kind: 'fs-branch', branchId: isNonEmptySegment(second, 'branch id') };
  }
  if (resource === 'fs' && first === 'snapshot') {
    return { kind: 'fs-snapshot', snapshotId: isNonEmptySegment(second, 'snapshot id') };
  }
  throw new Error(`unsupported agent-harbor resource type: ${resource ?? '(empty)'}`);
}

function routeFromExtensionUri(uri: vscode.Uri): AhUriRoute {
  const query = new URLSearchParams(uri.query);
  const nested = query.get('url');
  if (nested !== null) {
    return parseAgentHarborUri(nested);
  }

  const path = decodeURIComponent(uri.path.replace(/^\/+/, ''));
  if (path.startsWith('agent-harbor://')) {
    return parseAgentHarborUri(path);
  }
  throw new Error('VS Code Agent Harbor URI must include ?url=agent-harbor://...');
}

function sessionBranchId(session: TaskSessionInfo): string | undefined {
  const raw = session as TaskSessionInfo & { agentfs_branch_id?: string };
  return session.agentfsBranchId ?? raw.agentfs_branch_id;
}

function branchSessionId(branch: AgentFsBranchInfo): string | undefined {
  const raw = branch as AgentFsBranchInfo & { session_id?: string };
  return branch.sessionId ?? raw.session_id;
}

function branchWorkspacePath(branch: AgentFsBranchInfo): string | undefined {
  const raw = branch as AgentFsBranchInfo & { workspace_path?: string };
  return branch.workspacePath ?? raw.workspace_path;
}

function snapshotWorkspacePath(snapshot: SnapshotMetadata): string | undefined {
  const raw = snapshot as SnapshotMetadata & { workspace_path?: string };
  return snapshot.workspacePath ?? raw.workspace_path;
}

function newestBranch(branches: AgentFsBranchInfo[]): AgentFsBranchInfo | undefined {
  return [...branches].sort((left, right) => {
    return (
      right.updatedAt.localeCompare(left.updatedAt) ||
      right.createdAt.localeCompare(left.createdAt) ||
      right.id.localeCompare(left.id)
    );
  })[0];
}

function asRecord(value: unknown): Record<string, unknown> {
  return value !== null && typeof value === 'object' && !Array.isArray(value)
    ? (value as Record<string, unknown>)
    : {};
}

function stringRecord(value: unknown): Record<string, string> {
  return Object.fromEntries(
    Object.entries(asRecord(value)).filter(
      (entry): entry is [string, string] => typeof entry[1] === 'string',
    ),
  );
}

async function sidebarTaskIdForSession(
  client: AgentHarborDaemonClient,
  taskId: string,
  sessionId: string | undefined,
): Promise<string> {
  if (sessionId === undefined) {
    return taskId;
  }
  try {
    const sessions = await client.rest.listSessions({ perPage: 100 });
    const session = sessions.items.find(candidate => candidate.id === sessionId);
    const task = asRecord((session as unknown as { task?: unknown } | undefined)?.task);
    const labels = {
      ...stringRecord((session as unknown as { labels?: unknown } | undefined)?.labels),
      ...stringRecord(task['labels']),
    };
    return labels['agentHarbor.taskId'] ?? labels['agentHarborTaskId'] ?? taskId;
  } catch {
    return taskId;
  }
}

async function branchForTask(
  client: AgentHarborDaemonClient,
  taskId: string,
): Promise<{ branch?: AgentFsBranchInfo; sessionId?: string }> {
  const sessions = (await client.rest.getTaskSessions(taskId)).sessions;
  const branchesBySession = new Map<string, AgentFsBranchInfo[]>();
  for (const session of sessions) {
    const sessionId = session.id;
    const response = await client.rest.listAgentFsBranches({ sessionId });
    branchesBySession.set(sessionId, response.branches);
  }

  for (const session of sessions) {
    const branchId = sessionBranchId(session);
    if (branchId === undefined) {
      continue;
    }
    const branch =
      branchesBySession.get(session.id)?.find(candidate => candidate.id === branchId) ??
      (await client.rest.getAgentFsBranch(branchId));
    if (branch !== undefined) {
      return { branch, sessionId: session.id };
    }
  }

  const allBranches = [...branchesBySession.values()].flat();
  const branch = newestBranch(allBranches);
  const sessionId = branch !== undefined ? branchSessionId(branch) : sessions[0]?.id;
  return {
    ...(branch !== undefined ? { branch } : {}),
    ...(sessionId !== undefined ? { sessionId } : {}),
  };
}

async function daemonClient(
  daemonApi: Pick<AgentHarborExtensionApi, 'getDiagnostics' | 'refreshDaemonStatus'>,
): Promise<AgentHarborDaemonClient> {
  let diagnostics = daemonApi.getDiagnostics();
  if (diagnostics.status !== 'connected' || !diagnostics.endpoint) {
    diagnostics = await daemonApi.refreshDaemonStatus();
  }
  if (diagnostics.status !== 'connected' || !diagnostics.endpoint) {
    throw new Error(diagnostics.lastError ?? 'Agent Harbor daemon is not connected');
  }
  return createDaemonClient(diagnostics.endpoint);
}

export class AgentHarborUriHandler implements vscode.UriHandler, vscode.Disposable {
  private readonly disposables: vscode.Disposable[] = [];
  private lastResult: AhUriOpenResult | undefined;
  private lastError: string | undefined;

  constructor(
    private readonly output: vscode.OutputChannel,
    private readonly daemonApi: Pick<
      AgentHarborExtensionApi,
      'getDiagnostics' | 'refreshDaemonStatus'
    >,
    private readonly windowBroker: Pick<EditorWindowBroker, 'focusOrOpenTaskBranch'>,
    private readonly sidebar: Pick<AgentHarborSidebarProvider, 'focusTask'>,
  ) {}

  start(): void {
    this.disposables.push(
      vscode.window.registerUriHandler(this),
      vscode.commands.registerCommand('agentHarbor.uri.open', (uri: string) =>
        this.openAgentHarborUri(uri),
      ),
      vscode.commands.registerCommand(
        'agentHarbor.uri.handleExternal',
        (uri: string | vscode.Uri) =>
          this.handleUri(typeof uri === 'string' ? vscode.Uri.parse(uri) : uri),
      ),
      vscode.commands.registerCommand('agentHarbor.test.uri.state', () => this.diagnostics()),
    );
  }

  dispose(): void {
    for (const disposable of this.disposables.splice(0)) {
      disposable.dispose();
    }
  }

  async handleUri(uri: vscode.Uri): Promise<void> {
    await this.openRoute(routeFromExtensionUri(uri));
  }

  async openAgentHarborUri(uri: string): Promise<AhUriOpenResult> {
    return this.openRoute(parseAgentHarborUri(uri));
  }

  diagnostics(): { lastResult?: AhUriOpenResult; lastError?: string } {
    return {
      ...(this.lastResult !== undefined ? { lastResult: this.lastResult } : {}),
      ...(this.lastError !== undefined ? { lastError: this.lastError } : {}),
    };
  }

  private async openRoute(route: AhUriRoute): Promise<AhUriOpenResult> {
    try {
      const result = await this.openRouteInner(route);
      this.lastResult = result;
      this.lastError = undefined;
      return result;
    } catch (error) {
      const message = error instanceof Error ? error.message : String(error);
      this.lastError = message;
      this.output.appendLine(`Agent Harbor URI open failed: ${message}`);
      void vscode.window.showErrorMessage(`Agent Harbor URI open failed: ${message}`);
      throw error;
    }
  }

  private async openRouteInner(route: AhUriRoute): Promise<AhUriOpenResult> {
    const client = await daemonClient(this.daemonApi);

    if (route.kind === 'task') {
      const { branch, sessionId } = await branchForTask(client, route.taskId);
      const rootPath = branch !== undefined ? branchWorkspacePath(branch) : undefined;
      if (rootPath === undefined || rootPath.trim().length === 0) {
        throw new Error(`task ${route.taskId} does not have a local AgentFS branch path`);
      }
      await this.sidebar.focusTask(await sidebarTaskIdForSession(client, route.taskId, sessionId));
      await this.windowBroker.focusOrOpenTaskBranch({
        taskId: route.taskId,
        branchPath: rootPath,
      });
      return {
        route,
        rootPath,
        ...(branch !== undefined ? { branchId: branch.id } : {}),
        ...(sessionId !== undefined ? { sessionId } : {}),
      };
    }

    if (route.kind === 'fs-branch') {
      const branch = await client.rest.getAgentFsBranch(route.branchId);
      const rootPath = branchWorkspacePath(branch);
      if (rootPath === undefined || rootPath.trim().length === 0) {
        throw new Error(`branch ${route.branchId} does not have a local workspace path`);
      }
      await vscode.commands.executeCommand('vscode.openFolder', vscode.Uri.file(rootPath), {
        forceNewWindow: true,
      });
      const sessionId = branchSessionId(branch);
      return {
        route,
        rootPath,
        branchId: branch.id,
        ...(sessionId !== undefined ? { sessionId } : {}),
      };
    }

    const snapshot = await client.rest.getSnapshot(route.snapshotId);
    const rootPath = snapshotWorkspacePath(snapshot);
    if (rootPath === undefined || rootPath.trim().length === 0) {
      throw new Error(`snapshot ${route.snapshotId} does not have a local workspace path`);
    }
    await vscode.commands.executeCommand('vscode.openFolder', vscode.Uri.file(rootPath), {
      forceNewWindow: true,
    });
    return {
      route,
      rootPath,
      snapshotId: snapshot.id,
      ...(snapshot.sessionId !== undefined ? { sessionId: snapshot.sessionId } : {}),
    };
  }
}
