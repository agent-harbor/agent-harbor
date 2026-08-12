/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { describe, expect, it, vi } from 'vitest';
import { Workflow } from '../src/index.js';

/** Build the argv shape commander expects (`node script …`). */
function argv(...args: string[]): string[] {
  return ['node', 'workflow', ...args];
}

function capture(fn: () => void): string[] {
  const lines: string[] = [];
  const spy = vi.spyOn(console, 'log').mockImplementation(line => {
    lines.push(String(line));
  });
  try {
    fn();
  } finally {
    spy.mockRestore();
  }
  return lines;
}

describe('Workflow.parse', () => {
  it('binds positionals to their declared names', () => {
    const workflow = new Workflow({ name: '/spec', description: 'test' });
    workflow.addArgument('action', 'the action');
    workflow.addArgument('target', 'the target');

    const args = workflow.parse(argv('new', 'Build a task app'));
    expect(args.action).toBe('new');
    expect(args.target).toBe('Build a task app');
    expect(args.positional).toEqual(['new', 'Build a task app']);
  });

  it('lets an explicit flag win over the positional of the same name', () => {
    const workflow = new Workflow({ name: '/implement', description: 'test' });
    workflow.addArgument('milestones', 'selector');
    workflow.addOption('--milestones <selector>', 'selector');

    expect(workflow.parse(argv('--milestones', 'M1-M3')).milestones).toBe('M1-M3');
  });

  it('falls back to the positional when the flag is absent', () => {
    const workflow = new Workflow({ name: '/implement', description: 'test' });
    workflow.addArgument('milestones', 'selector');
    workflow.addOption('--milestones <selector>', 'selector');

    expect(workflow.parse(argv('M2')).milestones).toBe('M2');
  });

  it('exposes --stream / --no-stream as a tri-state on one key', () => {
    const build = () => {
      const workflow = new Workflow({ name: '/spec', description: 'test' });
      workflow.addOption('--stream', 'enable');
      workflow.addOption('--no-stream', 'disable');
      return workflow;
    };

    expect(build().parse(argv()).stream).toBeUndefined();
    expect(build().parse(argv('--stream')).stream).toBe(true);
    expect(build().parse(argv('--no-stream')).stream).toBe(false);
  });

  it('collects repeatable options instead of keeping only the last', () => {
    const workflow = new Workflow({ name: '/plan', description: 'test' });
    workflow.addOption('--tracks <name>', 'track', { repeatable: true });

    const args = workflow.parse(argv('--tracks', 'backend', '--tracks', 'frontend'));
    expect(args.tracks).toEqual(['backend', 'frontend']);
  });

  it('keeps a non-repeatable option scalar', () => {
    const workflow = new Workflow({ name: '/plan', description: 'test' });
    workflow.addOption('--output <file>', 'output');
    expect(workflow.parse(argv('--output', 'a.org')).output).toBe('a.org');
  });
});

describe('directive emission', () => {
  it('quotes only the arguments that need it', () => {
    const workflow = new Workflow({ name: '/spec', description: 'test' });
    const lines = capture(() =>
      workflow.emitRunScript('loops/spec-new.js', ['--deep', 'Build a task app']),
    );
    expect(lines).toEqual(['@run-script loops/spec-new.js --deep "Build a task app"']);
  });

  it('emits a bare directive when there are no arguments', () => {
    const workflow = new Workflow({ name: '/spec', description: 'test' });
    expect(capture(() => workflow.emitSpawnScript('loops/watch.js'))).toEqual([
      '@spawn-script loops/watch.js',
    ]);
  });
});

describe('completion hooks', () => {
  it('returns candidates for a registered option and nothing otherwise', async () => {
    const workflow = new Workflow({ name: '/implement', description: 'test' });
    workflow.addOption('--file <path>', 'plan file', {
      completion: async () => ['plan.milestones.org'],
    });

    await expect(workflow.complete('file', '')).resolves.toEqual(['plan.milestones.org']);
    await expect(workflow.complete('nope', '')).resolves.toEqual([]);
  });
});
