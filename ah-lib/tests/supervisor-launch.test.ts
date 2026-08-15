/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * The loop side of the `@launch-supervisor` seam.
 *
 * Two things are asserted here, and they are the two things that decide whether
 * a refinement campaign behaves: which completion contract each loop mode
 * hands the relaunch watchdog, and that the request the loop emits is the shape
 * the Rust side decodes.
 */

import * as fs from 'fs';
import * as os from 'os';
import * as path from 'path';
import { afterEach, describe, expect, it, vi } from 'vitest';

const { completionProbeFor } = await import('../loops/refinement.js');
const { emitLaunchSupervisor, writeSupervisorPrompt } = await import('../loops/utils.js');

const created: string[] = [];

function workspace(): string {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'ah-supervisor-'));
  created.push(dir);
  return dir;
}

afterEach(() => {
  vi.restoreAllMocks();
  while (created.length > 0) {
    fs.rmSync(created.pop() as string, { recursive: true, force: true });
  }
});

describe('completionProbeFor', () => {
  it('gives the agentic loop NO probe, so its watchdog is pure crash-resume', () => {
    // The supervisor decides when the critical findings are exhausted and ends
    // its turn. Handing it the ledger gate would relaunch a campaign that had
    // already said it was done.
    expect(completionProbeFor('agentic', '/repo/l.org')).toEqual({ kind: 'none' });
  });

  it('gives the smart loop the ledger gate, so the mechanical stop is deterministic', () => {
    expect(completionProbeFor('smart', '/repo/l.org')).toEqual({
      kind: 'refinement-ledger',
      path: '/repo/l.org',
    });
  });

  it('treats an unrecognised mode as crash-resume rather than gate-driven', () => {
    // Erring towards "do not relaunch" is the safe direction: an unexpected
    // mode must not acquire relaunch-until-converged behaviour by accident.
    expect(completionProbeFor('', '/repo/l.org')).toEqual({ kind: 'none' });
  });
});

describe('emitLaunchSupervisor', () => {
  it('writes the request beside the workspace and names it on the directive line', () => {
    const ws = workspace();
    const log = vi.spyOn(console, 'log').mockImplementation(() => {});

    const promptFile = writeSupervisorPrompt(ws, '# driver playbook\n');
    emitLaunchSupervisor({
      agent: 'codex',
      model: 'o5',
      workingCopy: 'worktree',
      pinAgent: true,
      workspace: ws,
      campaignLabel: 'project=demo',
      promptFile,
      maxRelaunches: 8,
      autoAnswer: ['questions'],
      completionProbe: { kind: 'refinement-ledger', path: '/repo/l.org' },
    });

    const line = log.mock.calls.map(call => String(call[0])).find(l => l.startsWith('@launch-'));
    expect(line).toBeDefined();
    const requestPath = (line as string).slice('@launch-supervisor '.length);
    const request = JSON.parse(fs.readFileSync(requestPath, 'utf8')) as Record<string, unknown>;

    // camelCase, because that is what the Rust decoder is pinned to.
    expect(request.agent).toBe('codex');
    expect(request.workingCopy).toBe('worktree');
    expect(request.pinAgent).toBe(true);
    expect(request.maxRelaunches).toBe(8);
    expect(request.autoAnswer).toEqual(['questions']);
    expect(request.completionProbe).toEqual({ kind: 'refinement-ledger', path: '/repo/l.org' });

    // The prompt travels as a file, and it is the prompt that was rendered.
    expect(fs.readFileSync(String(request.promptFile), 'utf8')).toBe('# driver playbook\n');
  });

  it('omits an unset consent boundary rather than materialising an empty one', () => {
    const ws = workspace();
    const log = vi.spyOn(console, 'log').mockImplementation(() => {});

    emitLaunchSupervisor({
      agent: 'claude',
      workspace: ws,
      campaignLabel: 'project=demo',
      promptFile: writeSupervisorPrompt(ws, 'p'),
      completionProbe: { kind: 'none' },
    });

    const line = log.mock.calls.map(call => String(call[0])).find(l => l.startsWith('@launch-'));
    const request = JSON.parse(
      fs.readFileSync((line as string).slice('@launch-supervisor '.length), 'utf8'),
    ) as Record<string, unknown>;

    expect(request).not.toHaveProperty('autoAnswer');
    expect(request).not.toHaveProperty('remoteServer');
  });
});
