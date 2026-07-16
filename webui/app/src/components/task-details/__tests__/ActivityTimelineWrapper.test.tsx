/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { appendFileSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { randomUUID } from 'node:crypto';

import { Show, batch, createSignal } from 'solid-js';
import { cleanup, fireEvent, render, waitFor } from '@solidjs/testing-library';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { ActivityTimeline } from '../ActivityTimeline';
import type { SessionEvent } from '~/lib/api';

function writeTestLog(name: string, body: string): string {
  const logDir = resolve(process.cwd(), '../../target/test-logs/webui');
  mkdirSync(logDir, { recursive: true });
  const path = resolve(logDir, `${name}-${Date.now()}-${randomUUID()}.log`);
  writeFileSync(path, body);
  return path;
}

function appendTestLog(path: string, lines: string[]): void {
  appendFileSync(path, `\n${lines.join('\n')}\n`);
}

describe('ActivityTimeline WebUI wrapper', () => {
  afterEach(() => {
    cleanup();
  });

  it('subscribes after the task route resolves the focused session id', async () => {
    const logPath = writeTestLog(
      'activity-timeline-wrapper-session-id-reactivity',
      [
        'initial_session_id=empty',
        'resolved_session_id=session-live-1',
        'expected=wrapper forwards the updated session id to the shared timeline',
      ].join('\n'),
    );
    const unsubscribe = vi.fn();
    const subscribeToSessionEvents = vi.fn(() => unsubscribe);
    const [sessionId, setSessionId] = createSignal('');

    render(() => (
      <ActivityTimeline
        sessionId={sessionId()}
        subscribeToSessionEvents={subscribeToSessionEvents}
      />
    ));

    expect(subscribeToSessionEvents, `log: ${logPath}`).not.toHaveBeenCalled();

    setSessionId('session-live-1');

    await waitFor(() => {
      expect(subscribeToSessionEvents, `log: ${logPath}`).toHaveBeenCalledWith(
        'session-live-1',
        expect.any(Function),
      );
    });
  });

  it('hydrates activity cards when REST timeline events arrive after mount', async () => {
    const logPath = writeTestLog(
      'activity-timeline-wrapper-late-initial-events',
      [
        'initial_events=empty',
        'late_event=orchestration/session_metadata',
        'expected=activity feed renders durable REST timeline activity',
      ].join('\n'),
    );
    const unsubscribe = vi.fn();
    const subscribeToSessionEvents = vi.fn(() => unsubscribe);
    const [initialEvents, setInitialEvents] = createSignal<SessionEvent[]>([]);

    render(() => (
      <ActivityTimeline
        sessionId="session-live-1"
        initialEvents={initialEvents()}
        subscribeToSessionEvents={subscribeToSessionEvents}
      />
    ));

    setInitialEvents([
      {
        type: 'orchestration',
        kind: 'session_metadata',
        targetSessionId: 'session-live-1',
        description: 'Dogfood timeline activity is available from REST',
        timestamp: Date.now(),
      } as SessionEvent,
    ]);

    await waitFor(() => {
      expect(document.body.textContent, `log: ${logPath}`).toContain(
        'Dogfood timeline activity is available from REST',
      );
    });
    expect(
      document.querySelector('[data-testid="loading-indicator"]'),
      `log: ${logPath}`,
    ).toBeNull();
    expect(document.body.textContent, `log: ${logPath}`).not.toContain(
      'Waiting for agent activity',
    );
  });

  it('keeps late REST timeline hydration reactive when mounted behind a route guard', async () => {
    const logPath = writeTestLog(
      'activity-timeline-wrapper-guarded-late-initial-events',
      [
        'route_guard=Show when session id resolves',
        'initial_events=empty',
        'late_event=orchestration/session_metadata',
        'expected=guarded activity feed still renders durable REST timeline activity',
      ].join('\n'),
    );
    const unsubscribe = vi.fn();
    const subscribeToSessionEvents = vi.fn(() => unsubscribe);
    const [sessionId, setSessionId] = createSignal('');
    const [initialEvents, setInitialEvents] = createSignal<SessionEvent[]>([]);

    render(() => (
      <Show when={sessionId()}>
        <ActivityTimeline
          sessionId={sessionId()}
          initialEvents={initialEvents()}
          subscribeToSessionEvents={subscribeToSessionEvents}
        />
      </Show>
    ));

    setSessionId('session-live-1');
    await waitFor(() => {
      expect(subscribeToSessionEvents, `log: ${logPath}`).toHaveBeenCalledWith(
        'session-live-1',
        expect.any(Function),
      );
    });

    setInitialEvents([
      {
        type: 'orchestration',
        kind: 'session_metadata',
        targetSessionId: 'session-live-1',
        description: 'Guarded dogfood timeline activity is available from REST',
        timestamp: Date.now(),
      } as SessionEvent,
    ]);

    await waitFor(() => {
      expect(document.body.textContent, `log: ${logPath}`).toContain(
        'Guarded dogfood timeline activity is available from REST',
      );
    });
    expect(
      document.querySelector('[data-testid="loading-indicator"]'),
      `log: ${logPath}`,
    ).toBeNull();
  });

  it('accepts an initialEvents accessor so route memos stay live after mount', async () => {
    const logPath = writeTestLog(
      'activity-timeline-wrapper-initial-events-accessor',
      [
        'initial_events=accessor',
        'late_event=orchestration/session_metadata',
        'expected=connected wrapper unwraps the accessor before hydrating the feed',
      ].join('\n'),
    );
    const unsubscribe = vi.fn();
    const subscribeToSessionEvents = vi.fn(() => unsubscribe);
    const [initialEvents, setInitialEvents] = createSignal<SessionEvent[]>([]);

    render(() => (
      <ActivityTimeline
        sessionId="session-live-1"
        initialEvents={initialEvents}
        subscribeToSessionEvents={subscribeToSessionEvents}
      />
    ));

    setInitialEvents([
      {
        type: 'orchestration',
        kind: 'session_metadata',
        targetSessionId: 'session-live-1',
        description: 'Accessor-backed dogfood timeline activity is available from REST',
        timestamp: Date.now(),
      } as SessionEvent,
    ]);

    await waitFor(() => {
      expect(document.body.textContent, `log: ${logPath}`).toContain(
        'Accessor-backed dogfood timeline activity is available from REST',
      );
    });
    expect(
      document.querySelector('[data-testid="loading-indicator"]'),
      `log: ${logPath}`,
    ).toBeNull();
  });

  it('does not duplicate a hydrated log when the SSE replay delivers the same record', async () => {
    const logPath = writeTestLog(
      'activity-timeline-wrapper-dedupes-hydrated-log-replay',
      [
        'initial_event=durable timeline log projected as orchestration/session_log_info',
        'live_event=SSE log replay with the same session, timestamp, and message',
        'expected=activity feed keeps one visible card for the same recorded activity',
      ].join('\n'),
    );
    const message = 'Agent process failed: agent process exited unsuccessfully: exit status: 1';
    const timestamp = 1783347648742;
    let emit: ((event: SessionEvent) => void) | undefined;
    const subscribeToSessionEvents = vi.fn(
      (_sessionId: string, handler: (event: SessionEvent) => void) => {
        emit = handler;
        return () => undefined;
      },
    );

    render(() => (
      <ActivityTimeline
        sessionId="session-live-1"
        initialEvents={[
          {
            type: 'orchestration',
            kind: 'session_log_info',
            targetSessionId: 'session-live-1',
            description: message,
            timestamp,
          } as SessionEvent,
        ]}
        subscribeToSessionEvents={subscribeToSessionEvents}
      />
    ));

    await waitFor(() => {
      expect(
        document.querySelectorAll('[data-testid="activity-card"]').length,
        `log: ${logPath}`,
      ).toBe(1);
    });
    expect(emit, `log: ${logPath}`).toBeDefined();

    emit?.({
      type: 'log',
      sessionId: 'session-live-1',
      level: 'error',
      message,
      ts: new Date(timestamp).toISOString(),
    } as SessionEvent);

    await waitFor(() => {
      expect(
        document.querySelectorAll('[data-testid="activity-card"]').length,
        `log: ${logPath}`,
      ).toBe(1);
    });
  });

  it('renders hero stop controls for route-hydrated running tool activity', async () => {
    const logPath = writeTestLog(
      'activity-timeline-wrapper-hero-stop-running-tool',
      [
        'initial_event=tool_execution without exit_code',
        'session_state=route-owned task details wrapper',
        'expected=hero stop control renders and calls the focused session stop handler',
      ].join('\n'),
    );
    const onHeroStop = vi.fn();
    const subscribeToSessionEvents = vi.fn(() => () => undefined);

    render(() => (
      <ActivityTimeline
        sessionId="session-live-1"
        sessionStatus="running"
        initialEvents={[
          {
            type: 'tool_execution',
            sessionId: 'session-live-1',
            tool_name: 'bash',
            tool_args: { command: 'sleep 60' },
            ts: new Date().toISOString(),
          } as SessionEvent,
        ]}
        subscribeToSessionEvents={subscribeToSessionEvents}
        onHeroStop={onHeroStop}
      />
    ));

    let stopButton: Element | null = null;
    await waitFor(() => {
      stopButton = document.querySelector('[data-testid="hero-stop-button"]');
      expect(stopButton, `log: ${logPath}`).not.toBeNull();
    });

    fireEvent.click(stopButton!);
    expect(onHeroStop, `log: ${logPath}`).toHaveBeenCalledOnce();
  });

  it.each(['completed', 'failed', 'cancelled', 'stopped'] as const)(
    'does not subscribe or expose stop for a %s session with active-looking activity',
    async status => {
      const logPath = writeTestLog(
        `activity-timeline-wrapper-terminal-${status}`,
        [
          `session_status=${status}`,
          'initial_event=tool_execution without exit_code',
          'expected=no SSE subscription and no stop action despite active-looking activity',
        ].join('\n'),
      );
      const onHeroStop = vi.fn();
      const subscribeToSessionEvents = vi.fn(() => () => undefined);

      render(() => (
        <ActivityTimeline
          sessionId={`session-${status}`}
          sessionStatus={status}
          initialEvents={[
            {
              type: 'tool_execution',
              sessionId: `session-${status}`,
              tool_name: 'bash',
              tool_args: { command: 'sleep 60' },
              ts: new Date().toISOString(),
            } as SessionEvent,
          ]}
          subscribeToSessionEvents={subscribeToSessionEvents}
          onHeroStop={onHeroStop}
        />
      ));

      await waitFor(() => {
        expect(
          document.querySelector('[data-testid="command-display"]'),
          `log: ${logPath}`,
        ).not.toBeNull();
      });
      expect(subscribeToSessionEvents, `log: ${logPath}`).not.toHaveBeenCalled();
      expect(
        document.querySelector('[data-testid="hero-stop-button"]'),
        `log: ${logPath}`,
      ).toBeNull();
      expect(onHeroStop, `log: ${logPath}`).not.toHaveBeenCalled();
    },
  );

  it('closes live SSE and removes stop when authoritative status becomes terminal', async () => {
    const logPath = writeTestLog(
      'activity-timeline-wrapper-active-to-terminal-rest-status',
      [
        'initial_status=running',
        'next_status=completed',
        'expected=existing subscription closes and stop action disappears',
      ].join('\n'),
    );
    const unsubscribe = vi.fn();
    const subscribeToSessionEvents = vi.fn(() => unsubscribe);
    const onHeroStop = vi.fn();
    const [status, setStatus] = createSignal<'running' | 'completed'>('running');

    render(() => (
      <ActivityTimeline
        sessionId="session-transition"
        sessionStatus={status()}
        initialEvents={[
          {
            type: 'tool_execution',
            sessionId: 'session-transition',
            tool_name: 'bash',
            tool_args: { command: 'sleep 60' },
            ts: new Date().toISOString(),
          } as SessionEvent,
        ]}
        subscribeToSessionEvents={subscribeToSessionEvents}
        onHeroStop={onHeroStop}
      />
    ));

    await waitFor(() => {
      expect(subscribeToSessionEvents, `log: ${logPath}`).toHaveBeenCalledOnce();
      expect(
        document.querySelector('[data-testid="hero-stop-button"]'),
        `log: ${logPath}`,
      ).not.toBeNull();
    });

    const staleStopButton = document.querySelector<HTMLButtonElement>(
      '[data-testid="hero-stop-button"]',
    );
    setStatus('completed');

    await waitFor(() => {
      expect(unsubscribe, `log: ${logPath}`).toHaveBeenCalledOnce();
      expect(
        document.querySelector('[data-testid="hero-stop-button"]'),
        `log: ${logPath}`,
      ).toBeNull();
    });

    staleStopButton?.click();
    expect(onHeroStop, `log: ${logPath}`).not.toHaveBeenCalled();
    appendTestLog(logPath, [
      `unsubscribe_calls=${unsubscribe.mock.calls.length}`,
      `stale_stop_callback_calls=${onHeroStop.mock.calls.length}`,
    ]);
  });

  it('keeps one subscription while authoritative status resolves from loading to active', async () => {
    const logPath = writeTestLog(
      'activity-timeline-wrapper-loading-to-running',
      [
        'initial_status=undefined',
        'resolved_status=running',
        'expected=loading is non-terminal and the existing subscription is retained',
      ].join('\n'),
    );
    const unsubscribe = vi.fn();
    const subscribeToSessionEvents = vi.fn(() => unsubscribe);
    const [status, setStatus] = createSignal<'running' | undefined>();

    render(() => (
      <ActivityTimeline
        sessionId="session-loading"
        {...(status() === undefined ? {} : { sessionStatus: status()! })}
        initialEvents={[
          {
            type: 'tool_execution',
            sessionId: 'session-loading',
            tool_name: 'bash',
            tool_args: { command: 'sleep 60' },
            ts: new Date().toISOString(),
          } as SessionEvent,
        ]}
        subscribeToSessionEvents={subscribeToSessionEvents}
        onHeroStop={vi.fn()}
      />
    ));

    await waitFor(() => {
      expect(subscribeToSessionEvents, `log: ${logPath}`).toHaveBeenCalledOnce();
      expect(
        document.querySelector('[data-testid="hero-stop-button"]'),
        `log: ${logPath}`,
      ).not.toBeNull();
    });

    setStatus('running');

    await waitFor(() => {
      expect(subscribeToSessionEvents, `log: ${logPath}`).toHaveBeenCalledOnce();
      expect(unsubscribe, `log: ${logPath}`).not.toHaveBeenCalled();
    });
    appendTestLog(logPath, [
      `subscribe_calls=${subscribeToSessionEvents.mock.calls.length}`,
      `unsubscribe_calls=${unsubscribe.mock.calls.length}`,
    ]);
  });

  it('closes a subscriber that synchronously reports terminal status before returning', async () => {
    const logPath = writeTestLog(
      'activity-timeline-wrapper-synchronous-terminal-status',
      [
        'rest_status=running',
        'subscription_behavior=emit completed synchronously before returning close handle',
        'expected=returned close handle is invoked and no stop action survives',
      ].join('\n'),
    );
    const unsubscribe = vi.fn();
    const onSessionTerminal = vi.fn();
    const subscribeToSessionEvents = vi.fn(
      (sessionId: string, handler: (event: SessionEvent) => void) => {
        handler({
          type: 'status',
          sessionId,
          status: 'completed',
          ts: new Date().toISOString(),
        } as SessionEvent);
        return unsubscribe;
      },
    );

    render(() => (
      <ActivityTimeline
        sessionId="session-sync-terminal"
        sessionStatus="running"
        initialEvents={[
          {
            type: 'tool_execution',
            sessionId: 'session-sync-terminal',
            tool_name: 'bash',
            tool_args: { command: 'sleep 60' },
            ts: new Date().toISOString(),
          } as SessionEvent,
        ]}
        subscribeToSessionEvents={subscribeToSessionEvents}
        onSessionTerminal={onSessionTerminal}
      />
    ));

    await waitFor(() => {
      expect(unsubscribe, `log: ${logPath}`).toHaveBeenCalledOnce();
      expect(onSessionTerminal, `log: ${logPath}`).toHaveBeenCalledWith('completed');
      expect(
        document.querySelector('[data-testid="hero-stop-button"]'),
        `log: ${logPath}`,
      ).toBeNull();
    });
    appendTestLog(logPath, [
      `subscribe_calls=${subscribeToSessionEvents.mock.calls.length}`,
      `unsubscribe_calls=${unsubscribe.mock.calls.length}`,
      `terminal_callbacks=${onSessionTerminal.mock.calls.length}`,
    ]);
  });

  it('resets ViewModels on session change and ignores events from the old subscription', async () => {
    const logPath = writeTestLog(
      'activity-timeline-wrapper-session-switch-isolation',
      [
        'initial_session=session-old',
        'next_session=session-new',
        'late_old_event=status failed',
        'expected=old cards disappear and the new session remains live',
      ].join('\n'),
    );
    const handlers = new Map<string, (event: SessionEvent) => void>();
    const unsubscribers = new Map<string, ReturnType<typeof vi.fn>>();
    const subscribeToSessionEvents = vi.fn(
      (sessionId: string, handler: (event: SessionEvent) => void) => {
        handlers.set(sessionId, handler);
        const unsubscribe = vi.fn();
        unsubscribers.set(sessionId, unsubscribe);
        return unsubscribe;
      },
    );
    const onHeroStop = vi.fn();
    const onSessionTerminal = vi.fn();
    const [sessionId, setSessionId] = createSignal('session-old');
    const [events, setEvents] = createSignal<SessionEvent[]>([
      {
        type: 'tool_execution',
        sessionId: 'session-old',
        tool_name: 'bash',
        tool_args: { command: 'old-command-marker' },
        ts: new Date().toISOString(),
      } as SessionEvent,
    ]);

    render(() => (
      <ActivityTimeline
        sessionId={sessionId()}
        sessionStatus="running"
        initialEvents={events}
        subscribeToSessionEvents={subscribeToSessionEvents}
        onHeroStop={onHeroStop}
        onSessionTerminal={onSessionTerminal}
      />
    ));

    await waitFor(() => {
      expect(document.body.textContent, `log: ${logPath}`).toContain('old-command-marker');
      expect(subscribeToSessionEvents, `log: ${logPath}`).toHaveBeenCalledWith(
        'session-old',
        expect.any(Function),
      );
    });

    batch(() => {
      setSessionId('session-new');
      setEvents([
        {
          type: 'tool_execution',
          sessionId: 'session-new',
          tool_name: 'bash',
          tool_args: { command: 'new-command-marker' },
          ts: new Date().toISOString(),
        } as SessionEvent,
      ]);
    });

    await waitFor(() => {
      expect(document.body.textContent, `log: ${logPath}`).not.toContain('old-command-marker');
      expect(document.body.textContent, `log: ${logPath}`).toContain('new-command-marker');
      expect(unsubscribers.get('session-old'), `log: ${logPath}`).toHaveBeenCalledOnce();
      expect(
        document.querySelector('[data-testid="hero-stop-button"]'),
        `log: ${logPath}`,
      ).not.toBeNull();
    });

    handlers.get('session-old')?.({
      type: 'status',
      sessionId: 'session-old',
      status: 'failed',
      ts: new Date().toISOString(),
    } as SessionEvent);

    await waitFor(() => {
      expect(onSessionTerminal, `log: ${logPath}`).not.toHaveBeenCalled();
      expect(
        document.querySelector('[data-testid="hero-stop-button"]'),
        `log: ${logPath}`,
      ).not.toBeNull();
    });
    fireEvent.click(document.querySelector('[data-testid="hero-stop-button"]')!);
    expect(onHeroStop, `log: ${logPath}`).toHaveBeenCalledOnce();
    appendTestLog(logPath, [
      `subscribe_calls=${subscribeToSessionEvents.mock.calls.length}`,
      `old_unsubscribe_calls=${unsubscribers.get('session-old')?.mock.calls.length ?? 0}`,
      `terminal_callbacks=${onSessionTerminal.mock.calls.length}`,
      `new_stop_callbacks=${onHeroStop.mock.calls.length}`,
    ]);
  });

  it('closes live SSE and reports a terminal status event to the route owner', async () => {
    const logPath = writeTestLog(
      'activity-timeline-wrapper-terminal-sse-status',
      [
        'initial_status=running',
        'sse_status=failed',
        'expected=subscription closes, stop disappears, and route callback receives failed',
      ].join('\n'),
    );
    const unsubscribe = vi.fn();
    const onSessionTerminal = vi.fn();
    let emit: ((event: SessionEvent) => void) | undefined;
    const subscribeToSessionEvents = vi.fn(
      (_sessionId: string, handler: (event: SessionEvent) => void) => {
        emit = handler;
        return unsubscribe;
      },
    );

    render(() => (
      <ActivityTimeline
        sessionId="session-status-event"
        sessionStatus="running"
        initialEvents={[
          {
            type: 'tool_execution',
            sessionId: 'session-status-event',
            tool_name: 'bash',
            tool_args: { command: 'sleep 60' },
            ts: new Date().toISOString(),
          } as SessionEvent,
        ]}
        subscribeToSessionEvents={subscribeToSessionEvents}
        onHeroStop={vi.fn()}
        onSessionTerminal={onSessionTerminal}
      />
    ));

    await waitFor(() => {
      expect(emit, `log: ${logPath}`).toBeDefined();
      expect(
        document.querySelector('[data-testid="hero-stop-button"]'),
        `log: ${logPath}`,
      ).not.toBeNull();
    });

    emit?.({
      type: 'status',
      sessionId: 'session-status-event',
      status: 'failed',
      ts: new Date().toISOString(),
    } as SessionEvent);

    await waitFor(() => {
      expect(unsubscribe, `log: ${logPath}`).toHaveBeenCalledOnce();
      expect(onSessionTerminal, `log: ${logPath}`).toHaveBeenCalledWith('failed');
      expect(
        document.querySelector('[data-testid="hero-stop-button"]'),
        `log: ${logPath}`,
      ).toBeNull();
    });
  });

  it('forwards the selected card moment when a branch insertion reports only its position', async () => {
    const logPath = writeTestLog(
      'activity-timeline-wrapper-branch-moment-recovery',
      [
        'shared_branch_callback=position only',
        'expected=route callback receives the selected durable card id',
      ].join('\n'),
    );
    const onBranch = vi.fn();

    render(() => (
      <ActivityTimeline
        sessionId="session-branch-moment"
        sessionStatus="completed"
        initialEvents={[
          {
            type: 'tool_execution',
            sessionId: 'session-branch-moment',
            tool_name: 'bash',
            tool_args: { command: 'printf first' },
            ts: '2026-07-13T20:00:01.000Z',
          } as SessionEvent,
          {
            type: 'tool_execution',
            sessionId: 'session-branch-moment',
            tool_name: 'bash',
            tool_args: { command: 'printf second' },
            ts: '2026-07-13T20:00:02.000Z',
          } as SessionEvent,
        ]}
        subscribeToSessionEvents={() => vi.fn()}
        onBranch={onBranch}
      />
    ));

    let firstCardId = '';
    await waitFor(() => {
      const cards = document.querySelectorAll<HTMLElement>('[data-card-id]');
      expect(cards, `log: ${logPath}`).toHaveLength(2);
      firstCardId = cards[0]?.dataset['cardId'] ?? '';
      expect(firstCardId, `log: ${logPath}`).not.toBe('');
    });

    const insertionPoint = document.querySelector<HTMLElement>(
      '[data-testid="branch-insertion-point"][data-position="1"]',
    );
    expect(insertionPoint, `log: ${logPath}`).not.toBeNull();
    fireEvent.mouseEnter(insertionPoint!);

    const branchButton = await waitFor(() => {
      const button = document.querySelector<HTMLElement>('[data-testid="branch-insertion-button"]');
      expect(button, `log: ${logPath}`).not.toBeNull();
      return button!;
    });
    fireEvent.click(branchButton);

    expect(onBranch, `log: ${logPath}`).toHaveBeenCalledWith(1, firstCardId);
    appendTestLog(logPath, [
      `selected_card_id=${firstCardId}`,
      `branch_callback=${JSON.stringify(onBranch.mock.calls[0])}`,
    ]);
  });

  it('starts route-owned timeline hydration and SSE subscriptions from client render effects', () => {
    const sourcePath = resolve(process.cwd(), 'src/components/task-details/ActivityTimeline.tsx');
    const source = readFileSync(sourcePath, 'utf8');

    const logPath = writeTestLog(
      'activity-timeline-wrapper-render-effect-subscription',
      [
        `source=${sourcePath}`,
        `uses_create_render_effect=${source.includes('createRenderEffect')}`,
        `guards_server=${source.includes('if (isServer) return;')}`,
        `uses_normal_create_effect=${source.includes('createEffect')}`,
        'expected=SolidStart task routes do not strand the live feed in Loading activity',
      ].join('\n'),
    );

    expect(source, `log: ${logPath}`).toContain('createRenderEffect');
    expect(source, `log: ${logPath}`).toContain("import { isServer } from 'solid-js/web'");
    expect(source, `log: ${logPath}`).toContain('if (isServer) return;');
    expect(source, `log: ${logPath}`).not.toContain('createEffect');
  });
});
