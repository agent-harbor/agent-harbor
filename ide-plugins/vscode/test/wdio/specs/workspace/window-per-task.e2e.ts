/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import crypto from 'node:crypto';
import fs from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';

import { browser, expect } from '@wdio/globals';

import { writeEvidence } from '../../helpers/artifacts';
import { openWorkspaceFolder } from '../../helpers/scenario';
import { waitForStatusBarText } from '../../helpers/workbench';

interface BrokerState {
  windowId: string;
  registeredRootBranchPath?: string;
  focusEventCount: number;
  lastDecision?: BrokerDecision;
}

interface BrokerDecision {
  action: 'focused-existing-window' | 'opened-new-window';
  branchPath: string;
  dryRun: boolean;
  windowId?: string;
}

async function brokerState(): Promise<BrokerState> {
  return browser.executeWorkbench(async vscode => {
    return (await vscode.commands.executeCommand(
      'agentHarbor.test.windowBroker.state',
    )) as BrokerState;
  });
}

async function focusOrOpen(request: {
  taskId: string;
  branchPath: string;
  forceNewWindow?: boolean;
  dryRun?: boolean;
}): Promise<BrokerDecision> {
  return browser.executeWorkbench(async (vscode, payload) => {
    return (await vscode.commands.executeCommand(
      'agentHarbor.test.windowBroker.focusOrOpen',
      payload,
    )) as BrokerDecision;
  }, request);
}

async function currentWorkspaceRoot(): Promise<string | undefined> {
  return browser.executeWorkbench(async vscode => {
    return vscode.workspace.workspaceFolders?.[0]?.uri.fsPath;
  });
}

async function prepareBranchFixture(name: string): Promise<{
  root: string;
  branchA: string;
  branchB: string;
  hashA: string;
  hashB: string;
}> {
  const parent = await fs.mkdtemp(
    path.join(process.env['AH_VSCODE_E2E_HARNESS_ROOT'] ?? os.tmpdir(), `${name}-`),
  );
  const branchA = path.join(parent, 'task-A-branch');
  const branchB = path.join(parent, 'task-B-branch');
  await fs.mkdir(branchA, { recursive: true });
  await fs.mkdir(branchB, { recursive: true });
  await fs.writeFile(path.join(branchA, 'sample.txt'), 'task-A branch content\n');
  await fs.writeFile(path.join(branchB, 'sample.txt'), 'task-B branch content\n');
  return {
    root: parent,
    branchA,
    branchB,
    hashA: await hashFile(path.join(branchA, 'sample.txt')),
    hashB: await hashFile(path.join(branchB, 'sample.txt')),
  };
}

async function hashFile(filePath: string): Promise<string> {
  return crypto
    .createHash('sha256')
    .update(await fs.readFile(filePath))
    .digest('hex');
}

async function waitForWindowRegistration(branchPath: string): Promise<BrokerState> {
  await browser.waitUntil(
    async () => {
      const state = await brokerState();
      return state.registeredRootBranchPath === branchPath;
    },
    {
      timeout: 10_000,
      interval: 100,
      timeoutMsg: `window broker did not register ${branchPath}`,
    },
  );
  return brokerState();
}

describe('Agent Harbor VS Code window-per-task workflow', () => {
  it('e2e_vscode_model_a_focus_existing_window', async () => {
    await waitForStatusBarText('AH ● connected', 10_000);
    const fixture = await prepareBranchFixture('window-per-task-focus');

    await openWorkspaceFolder(fixture.branchA);
    const registered = await waitForWindowRegistration(fixture.branchA);
    const beforeFocusCount = registered.focusEventCount;

    const decision = await focusOrOpen({
      taskId: 'task-A',
      branchPath: fixture.branchA,
    });
    await browser.waitUntil(async () => (await brokerState()).focusEventCount > beforeFocusCount, {
      timeout: 10_000,
      interval: 100,
      timeoutMsg: 'window broker did not receive the focus event',
    });

    const after = await brokerState();
    const root = await currentWorkspaceRoot();
    const hash = await hashFile(path.join(fixture.branchA, 'sample.txt'));

    expect(decision.action).toBe('focused-existing-window');
    expect(decision.windowId).toBe(registered.windowId);
    expect(root).toBe(fixture.branchA);
    expect(hash).toBe(fixture.hashA);
    expect(hash).not.toBe(fixture.hashB);

    await writeEvidence('e2e_vscode_model_a_focus_existing_window', {
      registered,
      after,
      decision,
      root,
      hash,
      fixture,
    });
    await fs.rm(fixture.root, { recursive: true, force: true });
  });

  it('e2e_vscode_model_a_open_new_window', async () => {
    await waitForStatusBarText('AH ● connected', 10_000);
    const fixture = await prepareBranchFixture('window-per-task-open');

    await openWorkspaceFolder(fixture.branchA);
    const registered = await waitForWindowRegistration(fixture.branchA);
    const decision = await focusOrOpen({
      taskId: 'task-B',
      branchPath: fixture.branchB,
      forceNewWindow: true,
      dryRun: true,
    });

    const root = await currentWorkspaceRoot();
    const hashA = await hashFile(path.join(fixture.branchA, 'sample.txt'));
    const hashB = await hashFile(path.join(fixture.branchB, 'sample.txt'));

    expect(decision.action).toBe('opened-new-window');
    expect(decision.dryRun).toBe(true);
    expect(decision.branchPath).toBe(fixture.branchB);
    expect(decision.branchPath).not.toBe(root);
    expect(root).toBe(fixture.branchA);
    expect(hashA).toBe(fixture.hashA);
    expect(hashB).toBe(fixture.hashB);
    expect(hashA).not.toBe(hashB);

    await writeEvidence('e2e_vscode_model_a_open_new_window', {
      registered,
      decision,
      root,
      fixture,
    });
    await fs.rm(fixture.root, { recursive: true, force: true });
  });
});
