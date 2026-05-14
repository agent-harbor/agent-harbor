/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { expect } from '@wdio/globals';
import fs from 'node:fs/promises';

import { writeEvidence } from '../../helpers/artifacts';
import { extensionDiagnostics, waitForStatusBarText } from '../../helpers/workbench';

describe('Agent Harbor VS Code daemon auto-start smoke', () => {
  it('e2e_vscode_daemon_auto_start', async () => {
    await waitForStatusBarText('AH ● connected', 15_000);
    const diagnostics = await extensionDiagnostics();
    const evidence = diagnostics.lastAutoStartEvidence as Record<string, unknown> | undefined;

    expect(diagnostics.status).toBe('connected');
    expect(Number(evidence?.spawnedPid)).toBeGreaterThan(0);
    expect(Number(evidence?.discoveredPid)).toBeGreaterThan(0);
    expect(Number(evidence?.discoveredPort)).toBeGreaterThan(0);
    expect(evidence?.ahPath).toBe(process.env['AH_VSCODE_E2E_AH_WRAPPER']);
    expect((diagnostics.lastDiscovery as any)?.pidFile?.pid).toBe(evidence?.discoveredPid);
    expect((diagnostics.lastDiscovery as any)?.pidFile?.port).toBe(evidence?.discoveredPort);
    expect((diagnostics.lastDiscovery as any)?.probe?.health?.status).toBe('ok');
    expect((diagnostics.lastDiscovery as any)?.probe?.capabilities?.mode).toBeDefined();

    const wrapperEvidencePath = process.env['AH_VSCODE_E2E_WRAPPER_EVIDENCE'];
    if (!wrapperEvidencePath) {
      throw new Error('AH_VSCODE_E2E_WRAPPER_EVIDENCE was not configured by WDIO harness');
    }
    const wrapperEvidence = JSON.parse(await fs.readFile(wrapperEvidencePath, 'utf8')) as {
      pid?: number;
      args?: string[];
    };
    expect(Number(wrapperEvidence.pid)).toBeGreaterThan(0);
    expect(wrapperEvidence.args).toEqual(['webui']);

    await writeEvidence('e2e_vscode_daemon_auto_start', {
      diagnostics,
      wrapperEvidence,
    });
  });
});
