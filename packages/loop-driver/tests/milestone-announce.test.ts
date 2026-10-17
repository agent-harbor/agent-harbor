/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The planning strategy announces every milestone its supervisor accepts on
 * the agent notification channel (`workflow.milestone_landed`,
 * specs/Agent-Notification-Channel.md § "2. Progress from sessions this agent
 * spawned"), through `ah milestone announce`. What the announcer publishes,
 * and that it refuses a milestone the file does not record as completed, is
 * pinned end to end in `crates/ah-cli/tests/milestone_landed.rs`; this file
 * pins the driver's half: the exact command it runs, the binary it runs it
 * with, and that a failed announcement never fails the campaign.
 */

import { describe, expect, it } from 'vitest';

import { announceLandedMilestone } from '../src/strategies/planning.js';

describe('announceLandedMilestone', () => {
  it('runs `ah milestone announce <id> <file>` with the binary ah implement handed it', async () => {
    const calls: Array<{ file: string; args: string[] }> = [];
    const logged: string[] = [];
    const ok = await announceLandedMilestone(
      '/repo/milestones/plan.milestones.org',
      'M3',
      message => logged.push(message),
      async (file, args) => {
        calls.push({ file, args });
      },
      '/opt/ah/bin/ah',
    );
    expect(ok).toBe(true);
    expect(calls).toEqual([
      {
        file: '/opt/ah/bin/ah',
        args: ['milestone', 'announce', 'M3', '/repo/milestones/plan.milestones.org'],
      },
    ]);
    expect(logged).toEqual([]);
  });

  it('logs and swallows a failed announcement instead of failing the campaign', async () => {
    const logged: string[] = [];
    const ok = await announceLandedMilestone(
      '/repo/plan.milestones.org',
      'M1',
      message => logged.push(message),
      async () => {
        throw new Error('milestone M1 is recorded as `planned`');
      },
      'ah',
    );
    expect(ok).toBe(false);
    expect(logged).toHaveLength(1);
    expect(logged[0]).toContain('M1');
    expect(logged[0]).toContain('non-fatal');
    expect(logged[0]).toContain('recorded as `planned`');
  });

  it('defaults to AH_BIN, which ah implement points at its own binary', async () => {
    const previous = process.env['AH_BIN'];
    process.env['AH_BIN'] = '/from/ah-implement/ah';
    try {
      const files: string[] = [];
      await announceLandedMilestone(
        '/repo/plan.milestones.org',
        'M2',
        () => {},
        async file => {
          files.push(file);
        },
      );
      expect(files).toEqual(['/from/ah-implement/ah']);
    } finally {
      if (previous === undefined) delete process.env['AH_BIN'];
      else process.env['AH_BIN'] = previous;
    }
  });

  it('announces nothing when it was not launched by ah implement', async () => {
    const previous = process.env['AH_BIN'];
    delete process.env['AH_BIN'];
    try {
      const runs: string[] = [];
      const logged: string[] = [];
      const ok = await announceLandedMilestone(
        '/repo/plan.milestones.org',
        'M2',
        message => logged.push(message),
        async file => {
          runs.push(file);
        },
      );
      expect(ok).toBe(false);
      expect(runs, 'no `ah` found on PATH is run in its place').toEqual([]);
      expect(logged.join('\n')).toContain('AH_BIN is unset');
    } finally {
      if (previous !== undefined) process.env['AH_BIN'] = previous;
    }
  });
});
