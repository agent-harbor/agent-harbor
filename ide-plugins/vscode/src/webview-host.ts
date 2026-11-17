/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import fs from 'node:fs/promises';
import { randomBytes } from 'node:crypto';
import path from 'node:path';
import { execFile } from 'node:child_process';
import { promisify } from 'node:util';

import type { SessionEvent } from '@agent-harbor/rest-client';
import type { SSEClient } from '@agent-harbor/sse-client';
import * as vscode from 'vscode';

import { createDaemonClient, type AgentHarborDaemonClient } from './daemon-client.js';
import { writeE2eEvidenceSync } from './e2e-evidence.js';
import { RESUME_COMMAND } from './session-state.js';
import type { AgentHarborExtensionDiagnostics, AgentHarborExtensionApi } from './extension.js';
import { sidebarFocusCommandSequence } from './sidebar-focus.js';
import type { EditorWindowBroker, FocusOrOpenTaskBranchRequest } from './window-broker.js';
import type { WorkspaceFoldersVM } from './workspace-folders.js';

interface ViteManifestEntry {
  file: string;
  css?: string[];
  imports?: string[];
}

type ViteManifest = Record<string, ViteManifestEntry>;

type WebviewToHostMessage =
  | { type: 'agentHarbor.ready' }
  | { type: 'agentHarbor.api.request'; requestId: string; method: string; args: unknown[] }
  | { type: 'agentHarbor.sse.subscribe'; subscriptionId: string; sessionId: string }
  | { type: 'agentHarbor.sse.unsubscribe'; subscriptionId: string };

type HostToWebviewMessage =
  | { type: 'agentHarbor.diagnostics'; diagnostics: AgentHarborExtensionDiagnostics }
  | { type: 'agentHarbor.selectTask'; taskId: string }
  | { type: 'agentHarbor.api.response'; requestId: string; ok: true; value: unknown }
  | { type: 'agentHarbor.api.response'; requestId: string; ok: false; error: string }
  | { type: 'agentHarbor.sse.open'; subscriptionId: string }
  | { type: 'agentHarbor.sse.close'; subscriptionId: string }
  | { type: 'agentHarbor.sse.error'; subscriptionId: string; error: string }
  | { type: 'agentHarbor.sse.event'; subscriptionId: string; event: SessionEvent };

interface EventHistoryResponse {
  events: SessionEvent[];
  has_more: boolean;
  oldest_timestamp: number;
  total_count: number;
}

const WEBVIEW_DIST_DIR = 'dist/webview';
const WEBVIEW_MANIFEST_PATH = `${WEBVIEW_DIST_DIR}/.vite/manifest.json`;
const WEBVIEW_ENTRY = 'src/webview/index.html';
const execFileAsync = promisify(execFile);

const ALLOWED_REST_METHODS = new Set([
  'createTask',
  'listSessions',
  'getSession',
  'getTaskSessions',
  'getTaskDiff',
  'diffSession',
  'listFeedback',
  'respondToFeedback',
  'getTaskMilestones',
  'createAgentHarborFsShare',
]);

interface AgentHarborFsPreviewRequest {
  uri: string;
}

interface AgentHarborFsPreviewOpener {
  openPreview(uri: string): Promise<string>;
}

interface WorkspaceDefaults {
  workspacePath?: string;
  branch?: string;
  workspaceFolderPath?: string;
  error?: string;
  launch: {
    agentType: string;
    agentVersion: string;
    model: string;
    workingCopyMode: string;
    taskExecutorEngine: string;
    acpStdioLaunchCommand?: {
      binary: string;
      args: string[];
    };
    llmProvider?: {
      apiStyle: 'openai' | 'anthropic';
      baseUrl: string;
      apiKey: string;
      model?: string;
    };
  };
}

function getNonce(): string {
  return randomBytes(24).toString('base64url');
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return value !== null && typeof value === 'object' && !Array.isArray(value);
}

function stringProperty(
  record: Record<string, unknown>,
  camel: string,
  snake?: string,
): string | undefined {
  const value = record[camel] ?? (snake !== undefined ? record[snake] : undefined);
  return typeof value === 'string' && value.length > 0 ? value : undefined;
}

function sessionWorkspacePath(session: Record<string, unknown>): string | undefined {
  const workspace = session['workspace'];
  if (isRecord(workspace)) {
    const mountPath = stringProperty(workspace, 'mountPath', 'mount_path');
    if (mountPath !== undefined) {
      return mountPath;
    }
  }
  return stringProperty(session, 'workspacePath', 'workspace_path');
}

function newestBranch(branches: unknown[]): Record<string, unknown> | undefined {
  return branches.filter(isRecord).sort((left, right) => {
    const leftUpdated = stringProperty(left, 'updatedAt', 'updated_at') ?? '';
    const rightUpdated = stringProperty(right, 'updatedAt', 'updated_at') ?? '';
    const leftCreated = stringProperty(left, 'createdAt', 'created_at') ?? '';
    const rightCreated = stringProperty(right, 'createdAt', 'created_at') ?? '';
    return (
      rightUpdated.localeCompare(leftUpdated) ||
      rightCreated.localeCompare(leftCreated) ||
      (stringProperty(right, 'id') ?? '').localeCompare(stringProperty(left, 'id') ?? '')
    );
  })[0];
}

function serializeError(error: unknown): string {
  if (error instanceof Error) {
    return error.message;
  }
  return String(error);
}

export class AgentHarborSidebarProvider implements vscode.WebviewViewProvider, vscode.Disposable {
  static readonly viewType = 'agentHarbor.sidebar';

  private view: vscode.WebviewView | undefined;
  private readonly disposables: vscode.Disposable[] = [];
  private readonly sseSubscriptions = new Map<string, SSEClient>();

  constructor(
    private readonly extensionUri: vscode.Uri,
    private readonly output: vscode.OutputChannel,
    private readonly daemonApi: Pick<
      AgentHarborExtensionApi,
      'getDiagnostics' | 'refreshDaemonStatus'
    >,
    private readonly windowBroker: Pick<EditorWindowBroker, 'focusOrOpenTaskBranch'>,
    private readonly workspaceFolders: Pick<
      WorkspaceFoldersVM,
      'focusTaskBranch' | 'focusProtocolTaskBranch' | 'mode'
    >,
    private readonly agentharborfs: AgentHarborFsPreviewOpener,
  ) {}

  async resolveWebviewView(webviewView: vscode.WebviewView): Promise<void> {
    this.view = webviewView;
    const { webview } = webviewView;
    webview.options = {
      enableScripts: true,
      localResourceRoots: [vscode.Uri.joinPath(this.extensionUri, WEBVIEW_DIST_DIR)],
    };
    webview.html = await this.renderHtml(webview);

    this.disposables.push(
      webview.onDidReceiveMessage(message => {
        void this.handleMessage(message as WebviewToHostMessage);
      }),
      webviewView.onDidDispose(() => {
        this.closeAllSseSubscriptions();
        if (this.view === webviewView) {
          this.view = undefined;
        }
      }),
    );
  }

  dispose(): void {
    this.closeAllSseSubscriptions();
    for (const disposable of this.disposables.splice(0)) {
      disposable.dispose();
    }
  }

  async focusTask(taskId: string): Promise<void> {
    for (const command of sidebarFocusCommandSequence()) {
      await vscode.commands.executeCommand(command);
    }
    await this.post({ type: 'agentHarbor.selectTask', taskId });
  }

  private async renderHtml(webview: vscode.Webview): Promise<string> {
    const nonce = getNonce();
    let entry: ViteManifestEntry;
    let manifest: ViteManifest;
    try {
      manifest = await this.readManifest();
      entry = manifest[WEBVIEW_ENTRY] ?? manifest['index.html'] ?? Object.values(manifest)[0]!;
    } catch (error) {
      const message = serializeError(error).replace(/[<>&]/g, char => {
        switch (char) {
          case '<':
            return '&lt;';
          case '>':
            return '&gt;';
          case '&':
            return '&amp;';
          default:
            return char;
        }
      });
      return `<!doctype html><html><body><pre>Agent Harbor webview bundle missing: ${message}</pre></body></html>`;
    }

    const scriptUri = webview.asWebviewUri(
      vscode.Uri.joinPath(this.extensionUri, WEBVIEW_DIST_DIR, entry.file),
    );
    const cssUris = this.collectCssUris(webview, manifest, entry);
    const csp = [
      "default-src 'none'",
      `img-src ${webview.cspSource} data:`,
      `font-src ${webview.cspSource}`,
      `style-src ${webview.cspSource}`,
      `script-src 'nonce-${nonce}'`,
      "connect-src 'none'",
      "base-uri 'none'",
      "form-action 'none'",
      "frame-ancestors 'none'",
    ].join('; ');

    return `<!doctype html>
<html lang="en">
  <head>
    <meta charset="UTF-8">
    <meta http-equiv="Content-Security-Policy" content="${csp}">
    <meta name="viewport" content="width=device-width, initial-scale=1.0">
    ${cssUris.map(uri => `<link rel="stylesheet" href="${uri}">`).join('\n    ')}
    <title>Agent Harbor</title>
  </head>
  <body>
    <div id="root"></div>
    <script nonce="${nonce}" type="module" src="${scriptUri}"></script>
  </body>
</html>`;
  }

  private async readManifest(): Promise<ViteManifest> {
    const manifestPath = path.join(this.extensionUri.fsPath, WEBVIEW_MANIFEST_PATH);
    const raw = await fs.readFile(manifestPath, 'utf8');
    return JSON.parse(raw) as ViteManifest;
  }

  private collectCssUris(
    webview: vscode.Webview,
    manifest: ViteManifest,
    entry: ViteManifestEntry,
  ): vscode.Uri[] {
    const cssFiles = new Set<string>();
    const visit = (candidate: ViteManifestEntry | undefined): void => {
      if (!candidate) {
        return;
      }
      for (const css of candidate.css ?? []) {
        cssFiles.add(css);
      }
      for (const imported of candidate.imports ?? []) {
        visit(manifest[imported]);
      }
    };
    visit(entry);
    return Array.from(cssFiles).map(css =>
      webview.asWebviewUri(vscode.Uri.joinPath(this.extensionUri, WEBVIEW_DIST_DIR, css)),
    );
  }

  private async handleMessage(message: WebviewToHostMessage): Promise<void> {
    if (!isRecord(message) || typeof message.type !== 'string') {
      return;
    }

    switch (message.type) {
      case 'agentHarbor.ready':
        await this.post({
          type: 'agentHarbor.diagnostics',
          diagnostics: this.daemonApi.getDiagnostics(),
        });
        break;
      case 'agentHarbor.api.request':
        await this.handleApiRequest(message);
        break;
      case 'agentHarbor.sse.subscribe':
        await this.handleSseSubscribe(message);
        break;
      case 'agentHarbor.sse.unsubscribe':
        this.closeSseSubscription(message.subscriptionId);
        break;
      default:
        break;
    }
  }

  private async handleApiRequest(
    message: Extract<WebviewToHostMessage, { type: 'agentHarbor.api.request' }>,
  ): Promise<void> {
    const args = Array.isArray(message.args) ? message.args : [];
    try {
      const value = await this.callApi(message.method, args);
      await this.post({
        type: 'agentHarbor.api.response',
        requestId: message.requestId,
        ok: true,
        value,
      });
    } catch (error) {
      await this.post({
        type: 'agentHarbor.api.response',
        requestId: message.requestId,
        ok: false,
        error: serializeError(error),
      });
    }
  }

  private async callApi(method: string, args: unknown[]): Promise<unknown> {
    if (method === 'resolveWorkspaceDefaults') {
      return this.resolveWorkspaceDefaults();
    }

    if (method === 'focusOrOpenTaskBranch') {
      return this.focusOrOpenTaskBranch(args);
    }

    if (method === 'openAgentHarborFsPreview') {
      return this.openAgentHarborFsPreview(args);
    }

    if (method === 'transcribeVoiceAudio') {
      return this.transcribeVoiceAudio(args);
    }

    if (method === 'transcribeVoiceFixture') {
      return this.transcribeVoiceFixture();
    }

    if (method === 'getVoiceMode') {
      return vscode.workspace
        .getConfiguration('agentHarbor')
        .get<string>('voiceInput.mode', 'click-to-talk');
    }

    if (method === 'startAlwaysOnVoice') {
      return this.startAlwaysOnVoice(args);
    }

    if (method === 'pushAlwaysOnVoiceChunk') {
      return this.pushAlwaysOnVoiceChunk(args);
    }

    if (method === 'stopAlwaysOnVoice') {
      return this.stopAlwaysOnVoice(args);
    }

    if (method === 'resumeTask') {
      // The Resume button: the same command as the chat-session item's menu,
      // which refuses a task that is not resumable and reports the outcome.
      const [taskId] = args;
      if (typeof taskId !== 'string' || taskId.length === 0) {
        throw new Error('resumeTask requires a task id');
      }
      return vscode.commands.executeCommand(RESUME_COMMAND, taskId);
    }

    if (method === 'copyTextToClipboard') {
      const [text] = args;
      if (typeof text !== 'string' || text.length === 0) {
        throw new Error('copyTextToClipboard requires non-empty text');
      }
      await vscode.env.clipboard.writeText(text);
      return { copied: true };
    }

    const client = await this.daemonClient();
    if (method === 'getSessionEventsHistory') {
      const [sessionId, limit] = args;
      if (typeof sessionId !== 'string') {
        throw new Error('getSessionEventsHistory requires a session id');
      }
      return this.getSessionEventsHistory(
        client,
        sessionId,
        typeof limit === 'number' ? limit : 200,
      );
    }

    if (method === 'listSessions') {
      const value = await client.rest.listSessions(
        ...(args as Parameters<typeof client.rest.listSessions>),
      );
      return this.enrichListSessionsWithBranches(client, value);
    }

    if (!ALLOWED_REST_METHODS.has(method)) {
      throw new Error(`REST method ${method} is not available to the sidebar`);
    }

    const rest = client.rest as unknown as Record<
      string,
      (...params: unknown[]) => Promise<unknown>
    >;
    const fn = rest[method];
    if (typeof fn !== 'function') {
      throw new Error(`REST method ${method} is not implemented by the daemon client`);
    }
    return fn.apply(client.rest, args);
  }

  private async enrichListSessionsWithBranches(
    client: AgentHarborDaemonClient,
    response: unknown,
  ): Promise<unknown> {
    if (!isRecord(response) || !Array.isArray(response['items'])) {
      return response;
    }

    const items = await Promise.all(
      response['items'].map(async item => {
        if (!isRecord(item)) {
          return item;
        }
        if (
          stringProperty(item, 'agentharborfsBranchId', 'agentharborfs_branch_id') !== undefined
        ) {
          return item;
        }

        const sessionId = stringProperty(item, 'id');
        const candidates: unknown[] = [];
        if (sessionId !== undefined) {
          const branches = await client.rest.listAgentHarborFsBranches({ sessionId });
          candidates.push(...branches.branches);
        }

        const branch =
          newestBranch(candidates) ??
          (await (async () => {
            const workspacePath = sessionWorkspacePath(item);
            if (workspacePath === undefined) {
              return undefined;
            }
            const branches = await client.rest.listAgentHarborFsBranches({ workspacePath });
            return newestBranch(branches.branches);
          })());
        const branchId = branch === undefined ? undefined : stringProperty(branch, 'id');
        return branchId === undefined ? item : { ...item, agentharborfsBranchId: branchId };
      }),
    );

    return { ...response, items };
  }

  private async focusOrOpenTaskBranch(args: unknown[]): Promise<unknown> {
    const [request] = args;
    if (!isRecord(request)) {
      throw new Error('focusOrOpenTaskBranch requires a request object');
    }
    const branchPath = request['branchPath'];
    if (typeof branchPath !== 'string' || branchPath.trim().length === 0) {
      throw new Error('focusOrOpenTaskBranch requires branchPath');
    }
    const payload: FocusOrOpenTaskBranchRequest = {
      branchPath,
      ...(typeof request['taskId'] === 'string' ? { taskId: request['taskId'] } : {}),
      ...(typeof request['branchId'] === 'string' ? { branchId: request['branchId'] } : {}),
      ...(typeof request['filePath'] === 'string' ? { filePath: request['filePath'] } : {}),
      ...(typeof request['forceNewWindow'] === 'boolean'
        ? { forceNewWindow: request['forceNewWindow'] }
        : {}),
    };
    const mode = this.workspaceFolders.mode();
    const configuredWorkspaceMode = vscode.workspace
      .getConfiguration('agentHarbor')
      .get<string>('workspaceMode', 'window-per-task');
    writeE2eEvidenceSync('webview-focus-or-open-task-branch', {
      kind: 'webview-focus-or-open-task-branch',
      mode,
      configuredWorkspaceMode,
      payload,
    });
    if (mode === 'multi-root-worktrees') {
      return this.workspaceFolders.focusTaskBranch(payload);
    }
    if (mode === 'protocol-branch-workspace' && payload.forceNewWindow !== true) {
      if (configuredWorkspaceMode === 'single-window-live-retarget') {
        writeE2eEvidenceSync('deprecated-live-retarget-alias-warning', {
          kind: 'deprecated-live-retarget-alias-warning',
          mode,
          configuredWorkspaceMode,
          taskId: payload.taskId,
          branchId: payload.branchId,
        });
        void vscode.window.showWarningMessage(
          'Agent Harbor single-window-live-retarget is deprecated and now uses BranchFS protocol workspaces.',
        );
      }
      return this.workspaceFolders.focusProtocolTaskBranch(payload);
    }
    return this.windowBroker.focusOrOpenTaskBranch(payload);
  }

  private async openAgentHarborFsPreview(args: unknown[]): Promise<unknown> {
    const [request] = args;
    if (!isRecord(request)) {
      throw new Error('openAgentHarborFsPreview requires a request object');
    }
    const uri = request['uri'];
    if (typeof uri !== 'string' || !uri.startsWith('agentharborfs://')) {
      throw new Error('openAgentHarborFsPreview requires an agentharborfs:// URI');
    }
    const payload: AgentHarborFsPreviewRequest = { uri };
    const opened = await this.agentharborfs.openPreview(payload.uri);
    this.output.appendLine(`Agent Harbor opened agentharborfs preview ${opened}`);
    return opened;
  }

  private async transcribeVoiceFixture(): Promise<unknown> {
    const fixturePath = process.env['AH_VOICE_FIXTURE_WAV'];
    if (!fixturePath) {
      throw new Error('AH_VOICE_FIXTURE_WAV is not configured');
    }
    const bytes = await fs.readFile(fixturePath);
    return this.transcribeVoiceBytes(bytes);
  }

  private async transcribeVoiceAudio(args: unknown[]): Promise<unknown> {
    const [base64Audio] = args;
    if (typeof base64Audio !== 'string' || base64Audio.length === 0) {
      throw new Error('transcribeVoiceAudio requires base64 WAV audio');
    }
    return this.transcribeVoiceBytes(Buffer.from(base64Audio, 'base64'));
  }

  private async transcribeVoiceBytes(bytes: Uint8Array): Promise<unknown> {
    const client = await this.daemonClient();
    const response = await fetch(`${client.apiBaseUrl}/voice/transcriptions`, {
      method: 'POST',
      headers: {
        Accept: 'application/json',
        'Content-Type': 'audio/wav',
      },
      body: Buffer.from(bytes),
    });
    if (!response.ok) {
      throw new Error(
        `voice transcription failed with HTTP ${response.status}: ${await response.text()}`,
      );
    }
    return response.json();
  }

  private async startAlwaysOnVoice(args: unknown[]): Promise<unknown> {
    const [options] = args;
    const client = await this.daemonClient();
    const response = await fetch(`${client.apiBaseUrl}/voice/always-on`, {
      method: 'POST',
      headers: {
        Accept: 'application/json',
        'Content-Type': 'application/json',
      },
      body: JSON.stringify(isRecord(options) ? options : {}),
    });
    if (!response.ok) {
      throw new Error(
        `always-on voice start failed with HTTP ${response.status}: ${await response.text()}`,
      );
    }
    return response.json();
  }

  private async pushAlwaysOnVoiceChunk(args: unknown[]): Promise<unknown> {
    const [streamId, base64Audio, sequence, last] = args;
    if (typeof streamId !== 'string' || streamId.length === 0) {
      throw new Error('pushAlwaysOnVoiceChunk requires a stream id');
    }
    if (typeof base64Audio !== 'string' || base64Audio.length === 0) {
      throw new Error('pushAlwaysOnVoiceChunk requires base64 WAV audio');
    }
    const client = await this.daemonClient();
    const response = await fetch(
      `${client.apiBaseUrl}/voice/always-on/${encodeURIComponent(streamId)}/chunks`,
      {
        method: 'POST',
        headers: {
          Accept: 'application/json',
          'Content-Type': 'application/json',
        },
        body: JSON.stringify({
          audioBase64: base64Audio,
          contentType: 'audio/wav',
          sequence: typeof sequence === 'number' ? sequence : undefined,
          last: last === true,
        }),
      },
    );
    if (!response.ok) {
      throw new Error(
        `always-on voice chunk failed with HTTP ${response.status}: ${await response.text()}`,
      );
    }
    return response.json();
  }

  private async stopAlwaysOnVoice(args: unknown[]): Promise<unknown> {
    const [streamId] = args;
    if (typeof streamId !== 'string' || streamId.length === 0) {
      throw new Error('stopAlwaysOnVoice requires a stream id');
    }
    const client = await this.daemonClient();
    const response = await fetch(
      `${client.apiBaseUrl}/voice/always-on/${encodeURIComponent(streamId)}`,
      {
        method: 'DELETE',
        headers: { Accept: 'application/json' },
      },
    );
    if (!response.ok) {
      throw new Error(
        `always-on voice stop failed with HTTP ${response.status}: ${await response.text()}`,
      );
    }
    return response.json();
  }

  private async resolveWorkspaceDefaults(): Promise<WorkspaceDefaults> {
    const folder = vscode.workspace.workspaceFolders?.find(
      candidate => candidate.uri.scheme === 'file',
    );
    const workspaceFolderPath = folder?.uri.fsPath;
    let workspacePath = workspaceFolderPath;
    let branch: string | undefined;
    let error: string | undefined;

    if (workspaceFolderPath !== undefined) {
      try {
        workspacePath =
          (await gitOutput(['rev-parse', '--show-toplevel'], workspaceFolderPath)) ||
          workspaceFolderPath;
        branch = await gitOutput(['rev-parse', '--abbrev-ref', 'HEAD'], workspaceFolderPath);
      } catch (gitError) {
        error = serializeError(gitError);
      }
    } else {
      error = 'Open a workspace folder before creating an Agent Harbor task.';
    }

    const config = vscode.workspace.getConfiguration('agentHarbor');
    const acpBinary = config.get<string>('newTask.acpCommandBinary', '').trim();
    const acpArgs = config.get<string[]>('newTask.acpCommandArgs', []);
    const llmBaseUrl = config.get<string>('newTask.llmProviderBaseUrl', '').trim();
    const llmApiKey = config.get<string>('newTask.llmProviderApiKey', '').trim();
    const llmProvider =
      llmBaseUrl.length > 0 && llmApiKey.length > 0
        ? {
            apiStyle: config.get<'openai' | 'anthropic'>(
              'newTask.llmProviderApiStyle',
              'anthropic',
            ),
            baseUrl: llmBaseUrl,
            apiKey: llmApiKey,
            model: config.get<string>('newTask.model', 'sonnet'),
          }
        : undefined;

    return {
      ...(workspacePath !== undefined ? { workspacePath } : {}),
      ...(branch !== undefined && branch.length > 0 ? { branch } : {}),
      ...(workspaceFolderPath !== undefined ? { workspaceFolderPath } : {}),
      ...(error !== undefined ? { error } : {}),
      launch: {
        agentType: config.get<string>('newTask.agentType', 'claude'),
        agentVersion: config.get<string>('newTask.agentVersion', 'latest'),
        model: config.get<string>('newTask.model', 'sonnet'),
        workingCopyMode: config.get<string>('newTask.workingCopyMode', 'in_place'),
        taskExecutorEngine: config.get<string>('newTask.taskExecutorEngine', 'agent-harbor'),
        ...(acpBinary.length > 0
          ? {
              acpStdioLaunchCommand: {
                binary: acpBinary,
                args: acpArgs,
              },
            }
          : {}),
        ...(llmProvider !== undefined ? { llmProvider } : {}),
      },
    };
  }

  private async getSessionEventsHistory(
    client: AgentHarborDaemonClient,
    sessionId: string,
    limit: number,
  ): Promise<EventHistoryResponse> {
    const boundedLimit = Math.max(1, Math.min(200, Math.trunc(limit)));
    const url = `${client.apiBaseUrl}/sessions/${encodeURIComponent(sessionId)}/events/history?limit=${boundedLimit}`;
    const response = await fetch(url, { headers: { Accept: 'application/json' } });
    if (!response.ok) {
      throw new Error(`event history request failed with HTTP ${response.status}`);
    }
    return (await response.json()) as EventHistoryResponse;
  }

  private async handleSseSubscribe(
    message: Extract<WebviewToHostMessage, { type: 'agentHarbor.sse.subscribe' }>,
  ): Promise<void> {
    this.closeSseSubscription(message.subscriptionId);
    try {
      const client = await this.daemonClient();
      const sse = client.createSessionEventsClient(message.sessionId, {
        reconnectDelayMs: 500,
        maxReconnectAttempts: 30,
      });
      sse.onOpen(() => {
        void this.post({ type: 'agentHarbor.sse.open', subscriptionId: message.subscriptionId });
      });
      sse.onClose(() => {
        void this.post({ type: 'agentHarbor.sse.close', subscriptionId: message.subscriptionId });
      });
      sse.onError(error => {
        void this.post({
          type: 'agentHarbor.sse.error',
          subscriptionId: message.subscriptionId,
          error: serializeError(error),
        });
      });
      sse.onEvent(event => {
        void this.post({
          type: 'agentHarbor.sse.event',
          subscriptionId: message.subscriptionId,
          event: event as SessionEvent,
        });
      });
      this.sseSubscriptions.set(message.subscriptionId, sse);
      sse.connect();
    } catch (error) {
      await this.post({
        type: 'agentHarbor.sse.error',
        subscriptionId: message.subscriptionId,
        error: serializeError(error),
      });
    }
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

  private closeSseSubscription(subscriptionId: string): void {
    const sse = this.sseSubscriptions.get(subscriptionId);
    if (!sse) {
      return;
    }
    sse.close();
    this.sseSubscriptions.delete(subscriptionId);
  }

  private closeAllSseSubscriptions(): void {
    for (const subscriptionId of Array.from(this.sseSubscriptions.keys())) {
      this.closeSseSubscription(subscriptionId);
    }
  }

  private async post(message: HostToWebviewMessage): Promise<void> {
    const ok = await this.view?.webview.postMessage(message);
    if (ok === false) {
      this.output.appendLine(`Agent Harbor sidebar message was not delivered: ${message.type}`);
    }
  }
}

async function gitOutput(args: string[], cwd: string): Promise<string> {
  const { stdout } = await execFileAsync('git', args, { cwd, timeout: 5000 });
  return stdout.trim();
}
