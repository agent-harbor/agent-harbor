/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { randomUUID } from 'node:crypto';
import path from 'node:path';

import type { EditorWindowFocusEvent, EditorWindowInfo } from '@agent-harbor/rest-client';
import type { SSEClient } from '@agent-harbor/sse-client';
import * as vscode from 'vscode';

import { createDaemonClient, type AgentHarborDaemonClient } from './daemon-client.js';
import type { AgentHarborExtensionApi } from './extension.js';

export interface FocusOrOpenTaskBranchRequest {
  taskId?: string;
  branchPath: string;
  branchId?: string;
  filePath?: string;
  forceNewWindow?: boolean;
  dryRun?: boolean;
}

export interface FocusOrOpenTaskBranchResult {
  action: 'focused-existing-window' | 'opened-new-window';
  branchPath: string;
  dryRun: boolean;
  windowId?: string;
}

export interface WindowBrokerDiagnostics {
  windowId: string;
  registeredRootBranchPath?: string;
  lastRegisterError?: string;
  focusEventCount: number;
  lastFocusEvent?: EditorWindowFocusEvent;
  lastDecision?: FocusOrOpenTaskBranchResult;
}

function serializeError(error: unknown): string {
  if (error instanceof Error) {
    return error.message;
  }
  return String(error);
}

function currentWorkspaceRoot(): string | undefined {
  const folder = vscode.workspace.workspaceFolders?.find(
    candidate => candidate.uri.scheme === 'file',
  );
  return folder?.uri.fsPath;
}

function normalizePathForCompare(value: string): string {
  const normalized = path.resolve(value);
  return process.platform === 'win32' ? normalized.toLowerCase() : normalized;
}

export class EditorWindowBroker implements vscode.Disposable {
  readonly windowId = randomUUID();

  private readonly disposables: vscode.Disposable[] = [];
  private registerTimer: NodeJS.Timeout | undefined;
  private focusEvents: SSEClient | undefined;
  private registeredEndpoint: string | undefined;
  private registeredRootBranchPath: string | undefined;
  private lastRegisterError: string | undefined;
  private focusEventCount = 0;
  private lastFocusEvent: EditorWindowFocusEvent | undefined;
  private lastDecision: FocusOrOpenTaskBranchResult | undefined;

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
        void this.registerCurrentWindow();
      }),
    );
    void this.registerCurrentWindow();
    this.registerTimer = setInterval(() => void this.registerCurrentWindow(), 1000);
  }

  dispose(): void {
    if (this.registerTimer) {
      clearInterval(this.registerTimer);
      this.registerTimer = undefined;
    }
    this.closeFocusEvents();
    for (const disposable of this.disposables.splice(0)) {
      disposable.dispose();
    }
  }

  diagnostics(): WindowBrokerDiagnostics {
    return {
      windowId: this.windowId,
      ...(this.registeredRootBranchPath !== undefined
        ? { registeredRootBranchPath: this.registeredRootBranchPath }
        : {}),
      ...(this.lastRegisterError !== undefined
        ? { lastRegisterError: this.lastRegisterError }
        : {}),
      focusEventCount: this.focusEventCount,
      ...(this.lastFocusEvent !== undefined ? { lastFocusEvent: this.lastFocusEvent } : {}),
      ...(this.lastDecision !== undefined ? { lastDecision: this.lastDecision } : {}),
    };
  }

  async focusOrOpenTaskBranch(
    request: FocusOrOpenTaskBranchRequest,
  ): Promise<FocusOrOpenTaskBranchResult> {
    const branchPath = request.branchPath.trim();
    if (!branchPath) {
      throw new Error('Task branch path is not available');
    }

    const client = await this.daemonClient();
    const windows = await client.rest.listEditorWindows();
    const matching = request.forceNewWindow
      ? undefined
      : windows.windows.find(window => pathsEqual(window.rootBranchPath, branchPath));

    if (matching) {
      if (!request.dryRun) {
        await client.rest.focusEditorWindow(matching.id);
      }
      const result: FocusOrOpenTaskBranchResult = {
        action: 'focused-existing-window',
        branchPath,
        dryRun: request.dryRun === true,
        windowId: matching.id,
      };
      this.lastDecision = result;
      return result;
    }

    if (!request.dryRun) {
      await vscode.commands.executeCommand('vscode.openFolder', vscode.Uri.file(branchPath), {
        forceNewWindow: true,
      });
    }
    const result: FocusOrOpenTaskBranchResult = {
      action: 'opened-new-window',
      branchPath,
      dryRun: request.dryRun === true,
    };
    this.lastDecision = result;
    return result;
  }

  private async registerCurrentWindow(): Promise<void> {
    const rootBranchPath = currentWorkspaceRoot();
    if (rootBranchPath === undefined) {
      this.closeFocusEvents();
      this.registeredRootBranchPath = undefined;
      return;
    }

    let client: AgentHarborDaemonClient;
    try {
      client = await this.daemonClient();
    } catch (error) {
      this.lastRegisterError = serializeError(error);
      this.closeFocusEvents();
      return;
    }

    try {
      const info = await client.rest.registerEditorWindow(this.windowId, {
        rootBranchPath,
        editor: 'vscode',
        ...(vscode.workspace.name !== undefined ? { label: vscode.workspace.name } : {}),
      });
      this.lastRegisterError = undefined;
      this.registeredRootBranchPath = info.rootBranchPath;
      this.ensureFocusEvents(client, info);
    } catch (error) {
      this.lastRegisterError = serializeError(error);
      this.output.appendLine(
        `Agent Harbor editor window registration failed: ${this.lastRegisterError}`,
      );
      this.closeFocusEvents();
    }
  }

  private ensureFocusEvents(client: AgentHarborDaemonClient, info: EditorWindowInfo): void {
    if (
      this.focusEvents !== undefined &&
      this.registeredEndpoint === client.apiBaseUrl &&
      this.registeredRootBranchPath === info.rootBranchPath
    ) {
      return;
    }

    this.closeFocusEvents();
    const events = client.createEditorWindowEventsClient(this.windowId, {
      reconnectDelayMs: 500,
      maxReconnectAttempts: 60,
    });
    events.onEvent(event => {
      const focusEvent = event as unknown as EditorWindowFocusEvent;
      if (focusEvent.type !== 'editor-window-focus' || focusEvent.windowId !== this.windowId) {
        return;
      }
      this.focusEventCount += 1;
      this.lastFocusEvent = focusEvent;
      void (async () => {
        try {
          await vscode.commands.executeCommand('workbench.action.focusWindow');
        } catch (error) {
          this.output.appendLine(
            `Agent Harbor focusWindow command failed: ${serializeError(error)}`,
          );
        }
      })();
    });
    events.onError(error => {
      this.output.appendLine(
        `Agent Harbor editor window focus SSE error: ${serializeError(error)}`,
      );
    });
    this.focusEvents = events;
    this.registeredEndpoint = client.apiBaseUrl;
    events.connect();
  }

  private closeFocusEvents(): void {
    this.focusEvents?.close();
    this.focusEvents = undefined;
    this.registeredEndpoint = undefined;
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

function pathsEqual(left: string, right: string): boolean {
  return normalizePathForCompare(left) === normalizePathForCompare(right);
}
