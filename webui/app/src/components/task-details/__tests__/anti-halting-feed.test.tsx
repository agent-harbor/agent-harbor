/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Tests for native Anti-Halting events rendered inside the Task Details
 * session feed (collapsed rows, in-place expansion, evidence, feedback,
 * interactive subprocess PTY lifecycle, and sidebar inspector trigger).
 */

import { describe, it, expect, vi, afterEach } from 'vitest';
import { render, fireEvent, cleanup } from '@solidjs/testing-library';
import { toFeedItems } from '@agent-harbor/webui-shared/lib/activity-feed/feed-items';
import type { SessionEvent } from '@agent-harbor/rest-client';

import { ActivityFeed } from '../ActivityFeed';
import { createInteractiveSubprocessSocket } from '../../../stand-ins/subprocess-terminal';

afterEach(() => {
  cleanup();
});

const t0 = Date.UTC(2026, 11, 17, 10, 0, 0);

const SAMPLE_EVENTS: SessionEvent[] = [
  {
    type: 'user_input',
    content: 'Fix pool contention and deploy staging.',
    timestamp: t0,
  } as unknown as SessionEvent,
  {
    type: 'tool_use',
    tool_name: 'Read',
    tool_args: { file_path: 'crates/storage/src/pool.rs' },
    tool_execution_id: 'call-1',
    timestamp: t0 + 1000,
  } as unknown as SessionEvent,
  {
    type: 'tool_result',
    tool_name: 'Read',
    tool_output: 'pub struct PoolConfig {}',
    tool_execution_id: 'call-1',
    status: 'completed',
    timestamp: t0 + 1500,
  } as unknown as SessionEvent,
  {
    type: 'anti_halting',
    kind: 'stall_concluded',
    commandId: 'cmd-deadlock-1',
    pid: 4242,
    command: 'cargo test -p storage',
    classification: 'deadlock',
    confidenceBps: 9400,
    diagnosticLevel: 'L2',
    summary: 'Concluded deadlock stall after 45s (L2)',
    evidenceJson: JSON.stringify({
      blockedState: '2 threads blocked in futex_wait_queue',
      stdoutTail: ['running 4 tests', 'test pool::upgrade ... '],
      processTree: ['PID 4242: cargo test -p storage', 'PID 4299: storage-tests'],
    }),
    recoveryAction: 'process_terminated',
    feedback: 'Acquire pool_mutex before tx_registry_lock.',
    ptyAttachable: false,
    timestamp: t0 + 5000,
  } as unknown as SessionEvent,
  {
    type: 'anti_halting',
    kind: 'interactive_backgrounded',
    commandId: 'cmd-deploy-7',
    pid: 5100,
    command: 'npm run deploy:staging',
    classification: 'interactive',
    confidenceBps: 9600,
    diagnosticLevel: 'L2',
    summary: 'Waiting on interactive confirmation prompt',
    evidenceJson: JSON.stringify({
      blockedState: 'Blocked in read(fd=0, /dev/pts/4)',
      stdoutTail: ['Deploy v2.4.1? [y/N]: '],
    }),
    recoveryAction: 'backgrounded_interactive_pty',
    ptyAttachable: true,
    timestamp: t0 + 8000,
  } as unknown as SessionEvent,
];

describe('Anti-Halting feed projection and rendering', () => {
  it('projects anti_halting events into FeedItems with structured evidence and PTY status', () => {
    const items = toFeedItems(SAMPLE_EVENTS, 1);
    const ahItems = items.filter(item => item.kind === 'anti-halting');
    expect(ahItems).toHaveLength(2);

    const deadlock = ahItems[0]!;
    expect(deadlock.antiHalting?.classification).toBe('deadlock');
    expect(deadlock.antiHalting?.confidencePct).toBe(94);
    expect(deadlock.antiHalting?.diagnosticLevel).toBe('L2');
    expect(deadlock.antiHalting?.ptyAttachable).toBe(false);
    expect(deadlock.antiHalting?.evidence?.blockedState).toContain('futex_wait_queue');
    expect(deadlock.antiHalting?.evidence?.processTree).toHaveLength(2);

    const interactive = ahItems[1]!;
    expect(interactive.antiHalting?.classification).toBe('interactive');
    expect(interactive.antiHalting?.ptyAttachable).toBe(true);
    expect(interactive.antiHalting?.commandId).toBe('cmd-deploy-7');
  });

  it('clears ptyAttachable when a matching command_returned event follows', () => {
    const withReturn: SessionEvent[] = [
      ...SAMPLE_EVENTS,
      {
        type: 'command_returned',
        commandId: 'cmd-deploy-7',
        outcome: 'exited',
        exitStatus: 0,
        lastOutput: ['Deployed v2.4.1'],
        ts: t0 + 15000,
      } as unknown as SessionEvent,
    ];
    const items = toFeedItems(withReturn, 1);
    const interactive = items.find(
      item =>
        item.kind === 'anti-halting' && item.antiHalting?.eventKind === 'interactive_backgrounded',
    );
    expect(interactive?.antiHalting?.ptyAttachable).toBe(false);
    expect(interactive?.antiHalting?.returnedOutcome).toBe('exited');
    expect(interactive?.antiHalting?.returnedExitStatus).toBe(0);
  });

  it('renders collapsed rows naturally and expands in-place with evidence, sidebar inspect, and live PTY embed', async () => {
    const onInspect = vi.fn();
    const { container } = render(() => (
      <ActivityFeed
        sessionId="ses-ah-test"
        sessionStatus="running"
        initialEvents={SAMPLE_EVENTS}
        initialEventsOwnerSessionId="ses-ah-test"
        subscribeToSessionEvents={() => () => {}}
        onInspectAntiHalting={onInspect}
        subprocessActions={{
          wsUrl: (sid, cmd) => `ws://localhost/api/v1/sessions/${sid}/subprocesses/${cmd}/terminal`,
          createSocket: () => createInteractiveSubprocessSocket('Deploy v2.4.1? [y/N]: '),
          interrupt: async () => undefined,
          handBack: async () => undefined,
          kill: async () => undefined,
        }}
      />
    ));

    const rows = container.querySelectorAll('[data-anti-halting-row]');
    expect(rows.length).toBe(2);
    // Collapsed at rest.
    expect(container.querySelector('[data-testid="anti-halting-expanded"]')).toBeNull();

    // Expand the deadlock row in-place.
    const deadlockHeader = rows[0]!.querySelector('[data-af-disclosure]') as HTMLButtonElement;
    expect(deadlockHeader).toBeTruthy();
    fireEvent.click(deadlockHeader);

    const expanded = rows[0]!.querySelector('[data-testid="anti-halting-expanded"]');
    expect(expanded).toBeTruthy();
    expect(expanded!.textContent).toContain('Deadlock / contention (94%)');
    expect(expanded!.textContent).toContain('futex_wait_queue');
    expect(expanded!.textContent).toContain('Acquire pool_mutex before tx_registry_lock.');

    // Sidebar inspect trigger works.
    const inspectBtn = rows[0]!.querySelector(
      '[data-testid="anti-halting-inspect-sidebar"]',
    ) as HTMLButtonElement;
    expect(inspectBtn).toBeTruthy();
    fireEvent.click(inspectBtn);
    expect(onInspect).toHaveBeenCalledTimes(1);

    // Expand the interactive PTY row and verify embedded subprocess terminal mounts.
    const ptyHeader = rows[1]!.querySelector('[data-af-disclosure]') as HTMLButtonElement;
    fireEvent.click(ptyHeader);

    const terminalSlot = rows[1]!.querySelector('[data-testid="subprocess-terminal-embed"]');
    expect(terminalSlot).toBeTruthy();
    expect(rows[1]!.querySelector('[data-testid="subprocess-terminal-ctrl-c"]')).toBeTruthy();
    expect(rows[1]!.querySelector('[data-testid="subprocess-terminal-hand-back"]')).toBeTruthy();
    expect(rows[1]!.querySelector('[data-testid="subprocess-terminal-kill"]')).toBeTruthy();
  });
});
