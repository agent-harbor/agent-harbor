/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { randomUUID } from 'node:crypto';

import { Show, createSignal } from 'solid-js';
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
