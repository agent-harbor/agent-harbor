/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import type {
  AgentHarborFsBranchInfo,
  CreateAgentHarborFsImportRequest,
  CreateAgentHarborFsImportResponse,
  TaskSessionInfo,
} from '@agent-harbor/rest-client';
import * as vscode from 'vscode';

import { createDaemonClient, type AgentHarborDaemonClient } from './daemon-client.js';
import type { AgentHarborExtensionApi } from './extension.js';
import type { AgentHarborSidebarProvider } from './webview-host.js';
import type { EditorWindowBroker } from './window-broker.js';

type AhUriRoute =
  | { kind: 'task'; taskId: string }
  | { kind: 'fs-branch'; branchId: string; host?: string; token?: string }
  | { kind: 'fs-snapshot'; snapshotId: string; host?: string; token?: string };

export interface AhUriOpenResult {
  route: AhUriRoute;
  rootPath?: string;
  branchId?: string;
  snapshotId?: string;
  sessionId?: string;
  importId?: string;
  mountPath?: string;
  sourceUrl?: string;
  lazyFetchEvidence?: unknown;
}

export interface AhUriImportStatus {
  state: 'fetching' | 'ready' | 'error';
  label: string;
  route?: AhUriRoute;
  importId?: string;
  mountPath?: string;
  sourceUrl?: string;
  error?: string;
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

  const host = optionalQueryValue(url.searchParams, 'host');
  const token = optionalQueryValue(url.searchParams, 'token');
  if (host !== undefined) {
    validateImportHost(host);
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
    const route: Extract<AhUriRoute, { kind: 'fs-branch' }> = {
      kind: 'fs-branch',
      branchId: isNonEmptySegment(second, 'branch id'),
    };
    if (host !== undefined) {
      route.host = host;
    }
    if (token !== undefined) {
      route.token = token;
    }
    return route;
  }
  if (resource === 'fs' && first === 'snapshot') {
    const route: Extract<AhUriRoute, { kind: 'fs-snapshot' }> = {
      kind: 'fs-snapshot',
      snapshotId: isNonEmptySegment(second, 'snapshot id'),
    };
    if (host !== undefined) {
      route.host = host;
    }
    if (token !== undefined) {
      route.token = token;
    }
    return route;
  }
  throw new Error(`unsupported agent-harbor resource type: ${resource ?? '(empty)'}`);
}

function withoutUndefined<T extends Record<string, unknown>>(value: T): T {
  return Object.fromEntries(
    Object.entries(value).filter(([, entryValue]) => entryValue !== undefined),
  ) as T;
}

function optionalQueryValue(query: URLSearchParams, key: string): string | undefined {
  const value = query.get(key);
  return value !== null && value.trim().length > 0 ? value : undefined;
}

function validateImportHost(host: string): void {
  let parsed: URL;
  try {
    parsed = new URL(host);
  } catch {
    return;
  }
  if (!['http:', 'https:'].includes(parsed.protocol)) {
    throw new Error(
      `unsupported Agent Harbor import host ${JSON.stringify(host)}: explicit URLs must use HTTP or HTTPS`,
    );
  }
  validateLoopbackImportHost(host, parsed);
}

function validateLoopbackImportHost(host: string, parsed = new URL(host)): void {
  const hostname = parsed.hostname.toLowerCase();
  const loopback =
    hostname === 'localhost' ||
    hostname === '127.0.0.1' ||
    hostname === '[::1]' ||
    hostname === '::1' ||
    hostname.startsWith('127.');
  if (!loopback) {
    throw new Error(
      `unsupported Agent Harbor import host ${JSON.stringify(host)}: direct HTTP imports must use a loopback URL; use a rendezvous host id for cross-machine imports`,
    );
  }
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
  const raw = session as TaskSessionInfo & { agentharborfs_branch_id?: string };
  return session.agentharborfsBranchId ?? raw.agentharborfs_branch_id;
}

function branchSessionId(branch: AgentHarborFsBranchInfo): string | undefined {
  const raw = branch as AgentHarborFsBranchInfo & { session_id?: string };
  return branch.sessionId ?? raw.session_id;
}

function branchWorkspacePath(branch: AgentHarborFsBranchInfo): string | undefined {
  const raw = branch as AgentHarborFsBranchInfo & { workspace_path?: string };
  return branch.workspacePath ?? raw.workspace_path;
}

function newestBranch(branches: AgentHarborFsBranchInfo[]): AgentHarborFsBranchInfo | undefined {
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
): Promise<{ branch?: AgentHarborFsBranchInfo; sessionId?: string }> {
  const sessions = (await client.rest.getTaskSessions(taskId)).sessions;
  const branchesBySession = new Map<string, AgentHarborFsBranchInfo[]>();
  for (const session of sessions) {
    const sessionId = session.id;
    const response = await client.rest.listAgentHarborFsBranches({ sessionId });
    branchesBySession.set(sessionId, response.branches);
  }

  for (const session of sessions) {
    const branchId = sessionBranchId(session);
    if (branchId === undefined) {
      continue;
    }
    const branch =
      branchesBySession.get(session.id)?.find(candidate => candidate.id === branchId) ??
      (await client.rest.getAgentHarborFsBranch(branchId));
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
  private lastImportStatus: AhUriImportStatus | undefined;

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

  diagnostics(): {
    lastResult?: AhUriOpenResult;
    lastError?: string;
    lastImportStatus?: AhUriImportStatus;
  } {
    return {
      ...(this.lastResult !== undefined ? { lastResult: this.lastResult } : {}),
      ...(this.lastError !== undefined ? { lastError: this.lastError } : {}),
      ...(this.lastImportStatus !== undefined ? { lastImportStatus: this.lastImportStatus } : {}),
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
      if (isFsRoute(route)) {
        this.lastImportStatus = {
          state: 'error',
          label: `Fetching ${fsRouteLabel(route)} failed`,
          route,
          error: message,
        };
      }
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
        throw new Error(`task ${route.taskId} does not have a local AgentHarborFS branch path`);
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

    return this.importAndOpenFsRoute(client, route);
  }

  private async importAndOpenFsRoute(
    client: AgentHarborDaemonClient,
    route: Extract<AhUriRoute, { kind: 'fs-branch' | 'fs-snapshot' }>,
  ): Promise<AhUriOpenResult> {
    const label = fsRouteLabel(route);
    const sourceUrl = importSourceUrl(route, client.baseUrl);
    const request: CreateAgentHarborFsImportRequest = {
      url: sourceUrl,
      materializationMode: 'full-ahr',
    };
    if (route.token !== undefined) {
      request.token = route.token;
    }
    this.lastImportStatus = {
      state: 'fetching',
      label: `Fetching ${label}...`,
      route,
      sourceUrl,
    };
    this.output.appendLine(`Agent Harbor URI import started: ${sourceUrl}`);

    const imported = await vscode.window.withProgress(
      {
        location: vscode.ProgressLocation.Notification,
        title: `Fetching ${label}...`,
        cancellable: false,
      },
      async () => client.rest.createAgentHarborFsImport(request),
    );
    const rootPath = imported.mountPath;
    if (rootPath.trim().length === 0) {
      throw new Error(`AgentHarborFS import ${imported.importId} did not return a mount path`);
    }
    await replaceWorkspaceRoot(rootPath, `Agent Harbor ${label}`);
    const lazyFetchEvidence = await importEvidence(client, imported);
    this.lastImportStatus = {
      state: 'ready',
      label: `${label} ready`,
      route,
      importId: imported.importId,
      mountPath: imported.mountPath,
      sourceUrl: imported.sourceUrl ?? sourceUrl,
    };
    this.output.appendLine(
      `Agent Harbor URI import ready: import=${imported.importId} mount=${imported.mountPath}`,
    );
    return withoutUndefined({
      route,
      rootPath,
      mountPath: imported.mountPath,
      importId: imported.importId,
      branchId: imported.branchId,
      sourceUrl: imported.sourceUrl ?? sourceUrl,
      lazyFetchEvidence,
      ...(route.kind === 'fs-snapshot' ? { snapshotId: route.snapshotId } : {}),
    });
  }
}

function isFsRoute(
  route: AhUriRoute,
): route is Extract<AhUriRoute, { kind: 'fs-branch' | 'fs-snapshot' }> {
  return route.kind === 'fs-branch' || route.kind === 'fs-snapshot';
}

function fsRouteLabel(route: Extract<AhUriRoute, { kind: 'fs-branch' | 'fs-snapshot' }>): string {
  return route.kind === 'fs-branch' ? 'branch' : 'snapshot';
}

function importSourceUrl(
  route: Extract<AhUriRoute, { kind: 'fs-branch' | 'fs-snapshot' }>,
  localBaseUrl: string,
): string {
  const host = route.host ?? localBaseUrl;
  validateImportHost(host);
  const id = route.kind === 'fs-branch' ? route.branchId : route.snapshotId;
  const sourceKind = route.kind === 'fs-branch' ? 'branch' : 'snapshot';
  const params = new URLSearchParams({ host });
  return `agent-harbor://fs/${sourceKind}/${encodeURIComponent(id)}?${params.toString()}`;
}

async function importEvidence(
  client: AgentHarborDaemonClient,
  imported: CreateAgentHarborFsImportResponse,
): Promise<unknown> {
  try {
    const status = await client.rest.getAgentHarborFsBranchStatus(imported.branchId);
    return status.import ?? status.fetch;
  } catch (error) {
    return { error: error instanceof Error ? error.message : String(error) };
  }
}

async function replaceWorkspaceRoot(rootPath: string, name: string): Promise<void> {
  const workspaceFolderCount = vscode.workspace.workspaceFolders?.length ?? 0;
  const updated = vscode.workspace.updateWorkspaceFolders(0, workspaceFolderCount, {
    uri: vscode.Uri.file(rootPath),
    name,
  });
  if (!updated) {
    throw new Error(`failed to open imported AgentHarborFS mount path: ${rootPath}`);
  }
  if (workspaceContainsRoot(rootPath)) {
    return;
  }

  await new Promise<void>((resolve, reject) => {
    const timeout = setTimeout(() => {
      subscription.dispose();
      reject(new Error(`timed out opening imported AgentHarborFS mount path: ${rootPath}`));
    }, 5000);

    const subscription = vscode.workspace.onDidChangeWorkspaceFolders(() => {
      if (!workspaceContainsRoot(rootPath)) {
        return;
      }
      clearTimeout(timeout);
      subscription?.dispose();
      resolve();
    });
  });
}

function workspaceContainsRoot(rootPath: string): boolean {
  return vscode.workspace.workspaceFolders?.some(folder => folder.uri.fsPath === rootPath) ?? false;
}
