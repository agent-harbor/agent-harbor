/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * What `ah implement --loop agentic` hands the relaunch watchdog.
 *
 * The watchdog relaunches an agentic supervisor that exits, cleanly or not,
 * while the campaign-complete probe says the campaign is not done, up to the
 * relaunch budget (default 3; 0 disables it). A supervisor that ends its turn
 * at a milestone boundary with work left exits cleanly, so the watchdog can
 * only catch it if the loop sends a probe that reads the milestones file, and
 * it only runs at all if the budget is not 0.
 *
 * The first case is an expected failure (`it.fails`): the loop sends no probe
 * and a budget of 0 today. Remove the marker when the loop sends both.
 */

import * as fs from 'fs';
import * as os from 'os';
import * as path from 'path';
import { afterEach, describe, expect, it, vi } from 'vitest';

const created: string[] = [];

afterEach(() => {
  vi.restoreAllMocks();
  while (created.length > 0) {
    fs.rmSync(created.pop() as string, { recursive: true, force: true });
  }
});

/** Run the REAL agentic implement loop once and return the launch request it emits. */
async function launchRequest(extraArgs: string[] = []): Promise<Record<string, unknown>> {
  const workspace = fs.mkdtempSync(path.join(os.tmpdir(), 'ah-agentic-relaunch-'));
  created.push(workspace);
  const milestoneFile = path.join(workspace, 'plan.milestones.org');
  fs.writeFileSync(
    milestoneFile,
    '* Milestones\n** M1: one\n   :PROPERTIES:\n   :status: planned\n   :END:\n',
  );

  const log = vi.spyOn(console, 'log').mockImplementation(() => {});
  const previous = process.argv;
  process.argv = [
    'node',
    'implement.js',
    '--agent=claude',
    `--workspace=${workspace}`,
    `--file=${milestoneFile}`,
    ...extraArgs,
  ];
  try {
    vi.resetModules();
    await import('../loops/agentic/implement.js');
  } finally {
    process.argv = previous;
  }

  const line = log.mock.calls
    .map(call => String(call[0]))
    .find(l => l.startsWith('@launch-supervisor '));
  expect(line, 'the loop emitted no @launch-supervisor directive').toBeDefined();
  const requestPath = (line as string).slice('@launch-supervisor '.length);
  const request = JSON.parse(fs.readFileSync(requestPath, 'utf8')) as Record<string, unknown>;
  expect(request.campaignLabel).toBe(`milestones=${milestoneFile}`);
  return { ...request, milestoneFile };
}

describe('agentic implement launch request', () => {
  it.fails('hands the watchdog a completion probe and the default relaunch budget', async () => {
    const request = await launchRequest();

    expect(request.maxRelaunches, 'default relaunch budget').toBe(3);
    expect(request.completionProbe, 'a probe the watchdog can ask').not.toEqual({ kind: 'none' });
    expect(
      JSON.stringify(request.completionProbe),
      'the probe reads the campaign milestones file',
    ).toContain(String(request.milestoneFile));
  });

  it('carries an explicit relaunch budget through (control)', async () => {
    const request = await launchRequest(['--max-relaunches=5']);

    expect(request.maxRelaunches).toBe(5);
  });
});
