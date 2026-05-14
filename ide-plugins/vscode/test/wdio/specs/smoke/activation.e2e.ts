/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { expect } from '@wdio/globals';

import { readWebuiPid, startRealDaemon, stopDaemonPid } from '../../helpers/daemon';
import { writeEvidence } from '../../helpers/artifacts';
import {
  extensionDiagnostics,
  refreshDaemonStatus,
  waitForStatusBarText,
} from '../../helpers/workbench';

describe('Agent Harbor VS Code activation smoke', () => {
  it('e2e_vscode_activation_smoke', async () => {
    await waitForStatusBarText('AH ● connected', 5000);
    const connected = await extensionDiagnostics();
    expect(connected.status).toBe('connected');
    expect((connected.lastDiscovery as any)?.probe?.health?.status).toBe('ok');
    expect((connected.lastDiscovery as any)?.probe?.capabilities?.mode).toBeDefined();

    const pidFilePath = process.env['AH_WEBUI_PID_FILE'];
    if (!pidFilePath) {
      throw new Error('AH_WEBUI_PID_FILE was not configured by WDIO harness');
    }
    const firstPid = await readWebuiPid(pidFilePath);
    await stopDaemonPid(firstPid.pid);
    await refreshDaemonStatus();
    await waitForStatusBarText('AH ✗ disconnected', 5000);

    const restarted = await startRealDaemon(
      process.env['AH_VSCODE_E2E_HARNESS_ROOT'] ?? '/tmp',
      pidFilePath,
    );
    await refreshDaemonStatus();
    await waitForStatusBarText('AH ● connected', 5000);
    const reconnected = await extensionDiagnostics();
    expect(reconnected.status).toBe('connected');
    expect((reconnected.lastDiscovery as any)?.probe?.health?.status).toBe('ok');
    expect((reconnected.lastDiscovery as any)?.probe?.capabilities?.mode).toBeDefined();
    expect((reconnected.lastDiscovery as any)?.pidFile?.pid).toBe(restarted.webuiPid.pid);
    expect(restarted.webuiPid.pid).not.toBe(firstPid.pid);

    await writeEvidence('e2e_vscode_activation_smoke', {
      connected,
      reconnected,
      restarted: {
        pidFilePath: restarted.pidFilePath,
        webuiPidFilePath: restarted.webuiPidFilePath,
        controlSockPath: restarted.controlSockPath,
        baseUrl: restarted.baseUrl,
        webuiPid: restarted.webuiPid,
      },
    });
    await stopDaemonPid(restarted.child.pid);
  });
});
