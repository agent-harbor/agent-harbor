/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import * as vscode from 'vscode';

import {
  autoStartDaemon,
  discoverDaemon,
  resolveWebuiPidFilePath,
  type AutoStartEvidence,
  type DaemonDiscoveryResult,
} from './daemon-discovery.js';
import { AgentFsController } from './agentfs.js';
import {
  AgentHarborChatSessionsController,
  shouldRegisterWebviewSurface,
} from './chat-sessions.js';
import { GracefulRefreshVM } from './graceful-refresh.js';
import { AgentHarborScmController } from './scm.js';
import {
  AGENT_HARBOR_SIDEBAR_FOCUS_COMMAND,
  sidebarFocusCommandSequence,
} from './sidebar-focus.js';
import { AgentHarborUriHandler } from './uri-handler.js';
import { AgentHarborSidebarProvider } from './webview-host.js';
import { EditorWindowBroker, type FocusOrOpenTaskBranchRequest } from './window-broker.js';
import { WorkspaceFoldersVM } from './workspace-folders.js';

type DaemonStatus = 'starting' | 'connected' | 'disconnected';

export interface AgentHarborExtensionDiagnostics {
  status: DaemonStatus;
  endpoint?: string;
  pidFilePath: string;
  lastProbeAt?: string;
  lastError?: string;
  lastDiscovery?: DaemonDiscoveryResult;
  lastAutoStartEvidence?: AutoStartEvidence;
}

export interface AgentHarborExtensionApi {
  getDiagnostics(): AgentHarborExtensionDiagnostics;
  refreshDaemonStatus(): Promise<AgentHarborExtensionDiagnostics>;
}

const STATUS_TEXT: Record<DaemonStatus, string> = {
  starting: 'AH ◐ starting',
  connected: 'AH ● connected',
  disconnected: 'AH ✗ disconnected',
};

const LAST_AUTOSTART_EVIDENCE_KEY = 'agentHarbor.lastAutoStartEvidence';
const MIN_AUTOSTART_RETRY_MS = 60_000;
const DEFAULT_DOCUMENTATION_URL = 'https://docs.agent-harbor.com/editor-support/vscode';

function setting<T>(key: string, fallback: T): T {
  return vscode.workspace.getConfiguration('agentHarbor').get<T>(key, fallback);
}

function optionalStringSetting(key: string): string | undefined {
  const value = setting<string>(key, '').trim();
  return value.length > 0 ? value : undefined;
}

function documentationUrl(): string {
  return optionalStringSetting('documentationUrl') ?? DEFAULT_DOCUMENTATION_URL;
}

function clampProbeInterval(value: number): number {
  return Number.isFinite(value) ? Math.max(250, value) : 1000;
}

function diagnosticError(result: DaemonDiscoveryResult): string | undefined {
  if (result.ok) {
    return undefined;
  }
  return result.error ?? result.reason;
}

class DaemonStatusController implements vscode.Disposable {
  private status: DaemonStatus = 'disconnected';
  private endpoint: string | undefined;
  private pidFilePath = resolveWebuiPidFilePath();
  private lastProbeAt: string | undefined;
  private lastError: string | undefined;
  private lastDiscovery: DaemonDiscoveryResult | undefined;
  private lastAutoStartEvidence: AutoStartEvidence | undefined;
  private timer: NodeJS.Timeout | undefined;
  private refreshInFlight: Promise<AgentHarborExtensionDiagnostics> | undefined;
  private lastAutoStartAttemptAt = 0;

  constructor(
    private readonly context: vscode.ExtensionContext,
    private readonly statusBarItem: vscode.StatusBarItem,
    private readonly output: vscode.OutputChannel,
  ) {}

  start(): void {
    this.statusBarItem.command = 'agentHarbor.daemon.showDiagnostics';
    this.statusBarItem.name = 'Agent Harbor Daemon';
    this.statusBarItem.show();
    this.setStatus('starting');
    void this.refreshDaemonStatus();
    this.resetTimer();
  }

  dispose(): void {
    if (this.timer) {
      clearInterval(this.timer);
      this.timer = undefined;
    }
  }

  getDiagnostics(): AgentHarborExtensionDiagnostics {
    const diagnostics: AgentHarborExtensionDiagnostics = {
      status: this.status,
      pidFilePath: this.pidFilePath,
    };
    if (this.endpoint !== undefined) {
      diagnostics.endpoint = this.endpoint;
    }
    if (this.lastProbeAt !== undefined) {
      diagnostics.lastProbeAt = this.lastProbeAt;
    }
    if (this.lastError !== undefined) {
      diagnostics.lastError = this.lastError;
    }
    if (this.lastDiscovery !== undefined) {
      diagnostics.lastDiscovery = this.lastDiscovery;
    }
    if (this.lastAutoStartEvidence !== undefined) {
      diagnostics.lastAutoStartEvidence = this.lastAutoStartEvidence;
    }
    return diagnostics;
  }

  async refreshDaemonStatus(): Promise<AgentHarborExtensionDiagnostics> {
    if (this.refreshInFlight) {
      return this.refreshInFlight;
    }

    this.refreshInFlight = this.refreshDaemonStatusInner().finally(() => {
      this.refreshInFlight = undefined;
    });
    return this.refreshInFlight;
  }

  showDiagnostics(): void {
    const diagnostics = this.getDiagnostics();
    this.output.clear();
    this.output.appendLine('Agent Harbor daemon diagnostics');
    this.output.appendLine(JSON.stringify(diagnostics, null, 2));
    this.output.show(true);
  }

  private async refreshDaemonStatusInner(): Promise<AgentHarborExtensionDiagnostics> {
    this.pidFilePath = optionalStringSetting('pidFilePath') ?? resolveWebuiPidFilePath();
    const discoveryOptions: Parameters<typeof discoverDaemon>[0] = {
      pidFilePath: this.pidFilePath,
    };
    const daemonUrl = optionalStringSetting('daemonUrl');
    if (daemonUrl !== undefined) {
      discoveryOptions.daemonUrl = daemonUrl;
    }
    const discovery = await discoverDaemon(discoveryOptions);
    this.lastDiscovery = discovery;

    if (discovery.ok) {
      this.recordConnected(discovery);
      return this.getDiagnostics();
    }

    this.endpoint = undefined;
    this.lastProbeAt = undefined;
    this.lastError = diagnosticError(discovery);

    const autoStartEnabled = setting<boolean>('autoStartDaemon', true);
    const canAutoStart = Date.now() - this.lastAutoStartAttemptAt >= MIN_AUTOSTART_RETRY_MS;
    if (!autoStartEnabled || !canAutoStart || optionalStringSetting('daemonUrl')) {
      this.setStatus('disconnected');
      return this.getDiagnostics();
    }

    this.lastAutoStartAttemptAt = Date.now();
    this.setStatus('starting');
    const autoStart = await autoStartDaemon({
      ahPath: setting<string>('ahPath', 'ah'),
      pidFilePath: this.pidFilePath,
      startupTimeoutMs: 10_000,
    });
    this.lastAutoStartEvidence = autoStart.evidence;
    await this.context.globalState.update(LAST_AUTOSTART_EVIDENCE_KEY, autoStart.evidence);

    this.lastDiscovery = autoStart.discovery;
    if (autoStart.discovery.ok) {
      this.recordConnected(autoStart.discovery);
      return this.getDiagnostics();
    }

    this.endpoint = undefined;
    this.lastProbeAt = undefined;
    this.lastError = autoStart.evidence.error ?? diagnosticError(autoStart.discovery);
    this.setStatus('disconnected');
    return this.getDiagnostics();
  }

  private recordConnected(discovery: Extract<DaemonDiscoveryResult, { ok: true }>): void {
    this.endpoint = discovery.endpoint;
    this.lastProbeAt = discovery.probe.probedAt;
    this.lastError = undefined;
    this.setStatus('connected');
  }

  private setStatus(status: DaemonStatus): void {
    this.status = status;
    this.statusBarItem.text = STATUS_TEXT[status];
    this.statusBarItem.tooltip =
      status === 'connected'
        ? `Agent Harbor daemon connected at ${this.endpoint ?? 'unknown endpoint'}`
        : 'Agent Harbor daemon is not connected';
  }

  private resetTimer(): void {
    if (this.timer) {
      clearInterval(this.timer);
    }
    const interval = clampProbeInterval(setting<number>('probeIntervalMs', 1000));
    this.timer = setInterval(() => void this.refreshDaemonStatus(), interval);
  }
}

export function activate(context: vscode.ExtensionContext): AgentHarborExtensionApi {
  const output = vscode.window.createOutputChannel('Agent Harbor');
  const statusBarItem = vscode.window.createStatusBarItem(vscode.StatusBarAlignment.Left, 100);
  const controller = new DaemonStatusController(context, statusBarItem, output);
  const windowBroker = new EditorWindowBroker(output, {
    getDiagnostics: () => controller.getDiagnostics(),
    refreshDaemonStatus: () => controller.refreshDaemonStatus(),
  });
  const agentfs = new AgentFsController(output, {
    getDiagnostics: () => controller.getDiagnostics(),
    refreshDaemonStatus: () => controller.refreshDaemonStatus(),
  });
  const workspaceFolders = new WorkspaceFoldersVM(output);
  const gracefulRefresh = new GracefulRefreshVM(output, {
    getDiagnostics: () => controller.getDiagnostics(),
    refreshDaemonStatus: () => controller.refreshDaemonStatus(),
  });
  const scm = new AgentHarborScmController(output, {
    getDiagnostics: () => controller.getDiagnostics(),
    refreshDaemonStatus: () => controller.refreshDaemonStatus(),
  });
  const chatSessions = new AgentHarborChatSessionsController(output, {
    getDiagnostics: () => controller.getDiagnostics(),
    refreshDaemonStatus: () => controller.refreshDaemonStatus(),
  });
  const sidebar = new AgentHarborSidebarProvider(
    context.extensionUri,
    output,
    {
      getDiagnostics: () => controller.getDiagnostics(),
      refreshDaemonStatus: () => controller.refreshDaemonStatus(),
    },
    windowBroker,
    workspaceFolders,
    gracefulRefresh,
    {
      openPreview: uri => agentfs.openPreview(uri),
    },
  );
  const uriHandler = new AgentHarborUriHandler(
    output,
    {
      getDiagnostics: () => controller.getDiagnostics(),
      refreshDaemonStatus: () => controller.refreshDaemonStatus(),
    },
    windowBroker,
    sidebar,
  );

  context.subscriptions.push(
    output,
    statusBarItem,
    controller,
    windowBroker,
    workspaceFolders,
    gracefulRefresh,
    agentfs,
    scm,
    chatSessions,
    sidebar,
    uriHandler,
    vscode.commands.registerCommand('agentHarbor.daemon.showDiagnostics', () => {
      controller.showDiagnostics();
    }),
    vscode.commands.registerCommand('agentHarbor.openDocumentation', async () => {
      await vscode.env.openExternal(vscode.Uri.parse(documentationUrl()));
    }),
    vscode.commands.registerCommand(AGENT_HARBOR_SIDEBAR_FOCUS_COMMAND, async () => {
      try {
        for (const command of sidebarFocusCommandSequence()) {
          await vscode.commands.executeCommand(command);
        }
      } catch (error) {
        output.appendLine(`Agent Harbor sidebar focus command was cancelled: ${String(error)}`);
      }
    }),
    vscode.commands.registerCommand('agentHarbor.test.windowBroker.state', () =>
      windowBroker.diagnostics(),
    ),
    vscode.commands.registerCommand(
      'agentHarbor.test.windowBroker.focusOrOpen',
      (request: FocusOrOpenTaskBranchRequest) => windowBroker.focusOrOpenTaskBranch(request),
    ),
  );

  if (shouldRegisterWebviewSurface()) {
    context.subscriptions.push(
      vscode.window.registerWebviewViewProvider(AgentHarborSidebarProvider.viewType, sidebar, {
        webviewOptions: { retainContextWhenHidden: true },
      }),
    );
  }

  controller.start();
  windowBroker.start();
  workspaceFolders.start();
  gracefulRefresh.start();
  agentfs.start();
  scm.start();
  chatSessions.start();
  uriHandler.start();

  return {
    getDiagnostics: () => controller.getDiagnostics(),
    refreshDaemonStatus: () => controller.refreshDaemonStatus(),
  };
}

export function deactivate(): void {
  // VS Code disposes all registered subscriptions from activate().
}
