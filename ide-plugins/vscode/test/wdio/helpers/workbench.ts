/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { browser, expect } from '@wdio/globals';

interface WorkbenchExtension {
  packageJSON?: {
    displayName?: string;
  };
  activate(): Promise<unknown>;
}

export async function statusBarText(): Promise<string> {
  return browser.execute(() => {
    const items = Array.from(document.querySelectorAll('.part.statusbar .statusbar-item'));
    const found = items.find(item => item.textContent?.includes('AH '));
    return found?.textContent?.replace(/\s+/g, ' ').trim() ?? '';
  });
}

export async function waitForStatusBarText(expected: string, timeoutMs = 5000): Promise<void> {
  await browser.waitUntil(async () => (await statusBarText()) === expected, {
    timeout: timeoutMs,
    interval: 100,
    timeoutMsg: `status bar did not become ${expected}; latest=${await statusBarText()}`,
  });
  await expect(await statusBarText()).toBe(expected);
}

export async function extensionDiagnostics(): Promise<Record<string, unknown>> {
  return browser.executeWorkbench(async vscode => {
    const extension = (vscode.extensions.all as WorkbenchExtension[]).find(
      (candidate: WorkbenchExtension) => candidate.packageJSON?.displayName === 'Agent Harbor',
    );
    if (!extension) {
      throw new Error('Agent Harbor extension is not installed');
    }
    const api = await extension.activate();
    const diagnosticsApi = api as { getDiagnostics?: () => Record<string, unknown> } | undefined;
    if (typeof diagnosticsApi?.getDiagnostics !== 'function') {
      throw new Error('Agent Harbor extension API did not expose getDiagnostics');
    }
    return diagnosticsApi.getDiagnostics();
  });
}

export async function refreshDaemonStatus(): Promise<Record<string, unknown>> {
  return browser.executeWorkbench(async vscode => {
    const extension = (vscode.extensions.all as WorkbenchExtension[]).find(
      (candidate: WorkbenchExtension) => candidate.packageJSON?.displayName === 'Agent Harbor',
    );
    if (!extension) {
      throw new Error('Agent Harbor extension is not installed');
    }
    const api = await extension.activate();
    const diagnosticsApi = api as
      | { refreshDaemonStatus?: () => Promise<Record<string, unknown>> }
      | undefined;
    if (typeof diagnosticsApi?.refreshDaemonStatus !== 'function') {
      throw new Error('Agent Harbor extension API did not expose refreshDaemonStatus');
    }
    return diagnosticsApi.refreshDaemonStatus();
  });
}
