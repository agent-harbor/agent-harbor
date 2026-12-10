/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { appendFileSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { randomUUID } from 'node:crypto';

import { Show, createSignal } from 'solid-js';
import { cleanup, fireEvent, render, waitFor } from '@solidjs/testing-library';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { ActivityFeed, type ForkSlot } from '../ActivityFeed';
import type { SessionEvent } from '~/lib/api';
import { ActivityTimelineVM } from '@agent-harbor/webui-shared/viewmodel/activity-timeline-vm';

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

function createActivityLinkSpansEvent(path: string, timestamp: number | string): SessionEvent {
  return {
    type: 'link_spans',
    source: 0,
    spans: [
      {
        kind: 0,
        start: 7,
        end: 7 + path.length,
        line: null,
        anchor_byte: 0,
        targets: [
          {
            path,
            exists: true,
            is_dir: false,
            modified_in_session: false,
          },
        ],
      },
    ],
    timestamp,
  };
}

describe('ActivityFeed WebUI wrapper', () => {
  afterEach(() => {
    cleanup();
    vi.restoreAllMocks();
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
      <ActivityFeed sessionId={sessionId()} subscribeToSessionEvents={subscribeToSessionEvents} />
    ));

    expect(subscribeToSessionEvents, `log: ${logPath}`).not.toHaveBeenCalled();

    setSessionId('session-live-1');

    await waitFor(() => {
      expect(subscribeToSessionEvents, `log: ${logPath}`).toHaveBeenCalledWith(
        'session-live-1',
        expect.any(Function),
        { replayRecentEvents: true },
      );
    });
  });

  it('hydrates activity cards when REST timeline events arrive after mount', async () => {
    const logPath = writeTestLog(
      'activity-timeline-wrapper-late-initial-events',
      [
        'initial_events=empty',
        'late_event=thought (an agent message)',
        'expected=activity feed renders durable REST timeline activity',
      ].join('\n'),
    );
    const unsubscribe = vi.fn();
    const subscribeToSessionEvents = vi.fn(() => unsubscribe);
    const [initialEvents, setInitialEvents] = createSignal<SessionEvent[]>([]);

    render(() => (
      <ActivityFeed
        sessionId="session-live-1"
        initialEvents={initialEvents()}
        initialEventsOwnerSessionId="session-live-1"
        subscribeToSessionEvents={subscribeToSessionEvents}
      />
    ));

    setInitialEvents([
      {
        type: 'thought',
        sessionId: 'session-live-1',
        thought: 'Dogfood timeline activity is available from REST',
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
        'late_event=thought (an agent message)',
        'expected=guarded activity feed still renders durable REST timeline activity',
      ].join('\n'),
    );
    const unsubscribe = vi.fn();
    const subscribeToSessionEvents = vi.fn(() => unsubscribe);
    const [sessionId, setSessionId] = createSignal('');
    const [initialEvents, setInitialEvents] = createSignal<SessionEvent[]>([]);

    render(() => (
      <Show when={sessionId()}>
        <ActivityFeed
          sessionId={sessionId()}
          initialEvents={initialEvents()}
          initialEventsOwnerSessionId="session-live-1"
          subscribeToSessionEvents={subscribeToSessionEvents}
        />
      </Show>
    ));

    setSessionId('session-live-1');
    await waitFor(() => {
      expect(subscribeToSessionEvents, `log: ${logPath}`).toHaveBeenCalledWith(
        'session-live-1',
        expect.any(Function),
        { replayRecentEvents: true },
      );
    });

    setInitialEvents([
      {
        type: 'thought',
        sessionId: 'session-live-1',
        thought: 'Guarded dogfood timeline activity is available from REST',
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
        'late_event=thought (an agent message)',
        'expected=connected wrapper unwraps the accessor before hydrating the feed',
      ].join('\n'),
    );
    const unsubscribe = vi.fn();
    const subscribeToSessionEvents = vi.fn(() => unsubscribe);
    const [initialEvents, setInitialEvents] = createSignal<SessionEvent[]>([]);

    render(() => (
      <ActivityFeed
        sessionId="session-live-1"
        initialEvents={initialEvents}
        initialEventsOwnerSessionId="session-live-1"
        subscribeToSessionEvents={subscribeToSessionEvents}
      />
    ));

    setInitialEvents([
      {
        type: 'thought',
        sessionId: 'session-live-1',
        thought: 'Accessor-backed dogfood timeline activity is available from REST',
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

  it('retains an SSE link source map until its late REST activity card hydrates', async () => {
    const logPath = writeTestLog(
      'activity-timeline-wrapper-early-link-spans-replay',
      [
        'sse_event=link_spans delivered before REST activity',
        'intervening_live_event=unrelated thinking card',
        'late_rest_event=thinking card containing src/foo.rs',
        'expected=source map bypasses the live card and links the REST card',
      ].join('\n'),
    );
    const [initialEvents, setInitialEvents] = createSignal<SessionEvent[]>([]);
    let emit: ((event: SessionEvent) => void) | undefined;
    const subscribeToSessionEvents = vi.fn(
      (_sessionId: string, handler: (event: SessionEvent) => void) => {
        emit = handler;
        handler({
          type: 'link_spans',
          source: 0,
          spans: [
            {
              kind: 0,
              start: 7,
              end: 17,
              line: null,
              anchor_byte: 0,
              targets: [
                {
                  path: 'src/foo.rs',
                  exists: true,
                  is_dir: false,
                  modified_in_session: false,
                },
              ],
            },
          ],
          timestamp: 1784200280812,
        } as SessionEvent);
        return () => undefined;
      },
    );

    render(() => (
      <ActivityFeed
        sessionId="session-link-race"
        initialEvents={initialEvents}
        subscribeToSessionEvents={subscribeToSessionEvents}
      />
    ));

    await waitFor(() => {
      expect(subscribeToSessionEvents, `log: ${logPath}`).toHaveBeenCalledOnce();
    });
    expect(
      document.querySelector('[data-testid="activity-file-link"]'),
      `log: ${logPath}`,
    ).toBeNull();

    emit?.({
      type: 'thinking',
      sessionId: 'session-link-race',
      thought: 'Unrelated live work continued.',
      ts: '2026-07-14T10:00:01Z',
    } as SessionEvent);
    await waitFor(() => {
      expect(
        document
          .querySelector('[data-testid="activity-timeline"]')
          ?.getAttribute('data-card-count'),
        `log: ${logPath}`,
      ).toBe('1');
    });
    expect(
      document.querySelector('[data-testid="activity-file-link"]'),
      `log: ${logPath}`,
    ).toBeNull();

    setInitialEvents([
      {
        type: 'thinking',
        sessionId: 'session-link-race',
        thought: 'Edited src/foo.rs during this pass.',
        ts: '2026-07-14T10:00:00Z',
      } as SessionEvent,
    ]);

    await waitFor(() => {
      const link = document.querySelector<HTMLElement>('[data-testid="activity-file-link"]');
      expect(link, `log: ${logPath}`).not.toBeNull();
      expect(link?.textContent, `log: ${logPath}`).toBe('src/foo.rs');
      expect(link?.dataset['filePath'], `log: ${logPath}`).toBe('src/foo.rs');
      expect(
        document
          .querySelector('[data-testid="activity-timeline"]')
          ?.getAttribute('data-card-count'),
        `log: ${logPath}`,
      ).toBe('2');
    });
  });

  it('keeps pending historical spans off a later live card returned by REST', async () => {
    const logPath = writeTestLog(
      'activity-timeline-wrapper-pending-historical-span-boundary',
      [
        'sse_order=pending spans A, live activity B, live spans B',
        'rest_order=activity A, activity B',
        'expected=A links src/a.rs while B retains its src/b.rs target',
      ].join('\n'),
    );
    const historicalA = {
      type: 'thinking',
      sessionId: 'session-link-boundary',
      thought: 'Edited src/a.rs during this pass.',
      ts: '2026-07-16T12:00:00.000Z',
    } as SessionEvent;
    const liveB = {
      type: 'thinking',
      sessionId: 'session-link-boundary',
      thought: 'Edited src/b.rs during this pass.',
      ts: '2026-07-16T12:00:01.000Z',
    } as SessionEvent;
    const [initialEvents, setInitialEvents] = createSignal<SessionEvent[]>([]);
    let emit: ((event: SessionEvent) => void) | undefined;
    const subscribeToSessionEvents = vi.fn(
      (_sessionId: string, handler: (event: SessionEvent) => void) => {
        emit = handler;
        return () => undefined;
      },
    );

    render(() => (
      <ActivityFeed
        sessionId="session-link-boundary"
        initialEvents={initialEvents}
        subscribeToSessionEvents={subscribeToSessionEvents}
      />
    ));

    await waitFor(() => {
      expect(emit, `log: ${logPath}`).toBeDefined();
    });
    emit?.(createActivityLinkSpansEvent('src/a.rs', 1784203200000));
    emit?.(liveB);
    emit?.(createActivityLinkSpansEvent('src/b.rs', 1784203201000));

    await waitFor(() => {
      const liveLink = document.querySelector<HTMLElement>('[data-testid="activity-file-link"]');
      expect(liveLink?.dataset['filePath'], `log: ${logPath}`).toBe('src/b.rs');
    });

    setInitialEvents([historicalA, liveB]);
    await waitFor(() => {
      expect(
        document
          .querySelector('[data-testid="activity-timeline"]')
          ?.getAttribute('data-card-count'),
        `log: ${logPath}`,
      ).toBe('2');
    });

    const cards = Array.from(document.querySelectorAll<HTMLElement>('[data-feed-row]'));
    const cardA = cards.find(card => card.textContent?.includes('src/a.rs'));
    const cardB = cards.find(card => card.textContent?.includes('src/b.rs'));
    const linkA = cardA?.querySelector<HTMLElement>('[data-testid="activity-file-link"]');
    const linkB = cardB?.querySelector<HTMLElement>('[data-testid="activity-file-link"]');
    appendTestLog(logPath, [
      `card_count=${cards.length}`,
      `activity_a_target=${linkA?.dataset['filePath'] ?? 'missing'}`,
      `activity_b_target=${linkB?.dataset['filePath'] ?? 'missing'}`,
    ]);

    expect(linkA?.dataset['filePath'], `log: ${logPath}`).toBe('src/a.rs');
    expect(linkB?.dataset['filePath'], `log: ${logPath}`).toBe('src/b.rs');
  });

  it('keeps a newer pending SSE source map across interleaved REST source maps', async () => {
    const logPath = writeTestLog(
      'activity-timeline-wrapper-rest-spans-preserve-pending-sse',
      [
        'sse_order=pending spans B',
        'rest_order=activity A, spans A, activity B',
        'expected=REST links A while the pending SSE source map still links B',
      ].join('\n'),
    );
    const timestampA = '1784203500000000100';
    const timestampSpansA = '1784203500000000200';
    const timestampB = '1784203500000000300';
    const timestampSpansB = '1784203500000000400';
    const historicalA = {
      type: 'thinking',
      sessionId: 'session-link-interleaved-rest',
      thought: 'Edited src/a.rs during this pass.',
      ts: timestampA,
    } as SessionEvent;
    const historicalB = {
      type: 'thinking',
      sessionId: 'session-link-interleaved-rest',
      thought: 'Edited src/b.rs during this pass.',
      ts: timestampB,
    } as SessionEvent;
    const spansA = createActivityLinkSpansEvent('src/a.rs', timestampSpansA);
    const spansB = createActivityLinkSpansEvent('src/b.rs', timestampSpansB);
    const [initialEvents, setInitialEvents] = createSignal<SessionEvent[]>([]);
    let emit: ((event: SessionEvent) => void) | undefined;
    const subscribeToSessionEvents = vi.fn(
      (_sessionId: string, handler: (event: SessionEvent) => void) => {
        emit = handler;
        return () => undefined;
      },
    );

    render(() => (
      <ActivityFeed
        sessionId="session-link-interleaved-rest"
        initialEvents={initialEvents}
        subscribeToSessionEvents={subscribeToSessionEvents}
      />
    ));

    await waitFor(() => {
      expect(emit, `log: ${logPath}`).toBeDefined();
    });
    emit?.(spansB);
    setInitialEvents([historicalA, spansA, historicalB]);

    let targetA: string | undefined;
    let targetB: string | undefined;
    await waitFor(() => {
      const cards = Array.from(document.querySelectorAll<HTMLElement>('[data-feed-row]'));
      const cardA = cards.find(card => card.textContent?.includes('src/a.rs'));
      const cardB = cards.find(card => card.textContent?.includes('src/b.rs'));
      targetA = cardA?.querySelector<HTMLElement>('[data-testid="activity-file-link"]')?.dataset[
        'filePath'
      ];
      targetB = cardB?.querySelector<HTMLElement>('[data-testid="activity-file-link"]')?.dataset[
        'filePath'
      ];
      expect(cards.length, `log: ${logPath}`).toBe(2);
      expect(targetA, `log: ${logPath}`).toBe('src/a.rs');
      expect(targetB, `log: ${logPath}`).toBe('src/b.rs');
    });
    appendTestLog(logPath, [
      'card_count=2',
      `activity_a_target=${targetA ?? 'missing'}`,
      `activity_b_target=${targetB ?? 'missing'}`,
    ]);
  });

  it('preserves nanosecond source-map ordering within one rendered millisecond', async () => {
    const logPath = writeTestLog(
      'activity-timeline-wrapper-nanosecond-span-correlation',
      [
        'sse_order=pending spans A',
        'rest_order=activity A, activity B',
        'raw_order=A < spans A < B within the same epoch millisecond',
        'later_sse_order=duplicate activity B, spans B',
        'expected=bigint timestamp boundary keeps A and B source maps independent',
      ].join('\n'),
    );
    const timestampA = '1784203800000000100';
    const timestampSpansA = '1784203800000000200';
    const timestampB = '1784203800000000300';
    const timestampSpansB = '1784203800000000400';
    const historicalA = {
      type: 'thinking',
      sessionId: 'session-link-rest-ahead',
      thought: 'Edited src/a.rs during this pass.',
      ts: timestampA,
    } as SessionEvent;
    const restAheadB = {
      type: 'thinking',
      sessionId: 'session-link-rest-ahead',
      thought: 'Edited src/b.rs during this pass.',
      ts: timestampB,
    } as SessionEvent;
    const [initialEvents, setInitialEvents] = createSignal<SessionEvent[]>([]);
    let emit: ((event: SessionEvent) => void) | undefined;
    const subscribeToSessionEvents = vi.fn(
      (_sessionId: string, handler: (event: SessionEvent) => void) => {
        emit = handler;
        return () => undefined;
      },
    );

    render(() => (
      <ActivityFeed
        sessionId="session-link-rest-ahead"
        initialEvents={initialEvents}
        subscribeToSessionEvents={subscribeToSessionEvents}
      />
    ));
    await waitFor(() => {
      expect(emit, `log: ${logPath}`).toBeDefined();
    });

    emit?.(createActivityLinkSpansEvent('src/a.rs', timestampSpansA));
    setInitialEvents([historicalA, restAheadB]);

    let cardA: HTMLElement | undefined;
    let cardB: HTMLElement | undefined;
    await waitFor(() => {
      const cards = Array.from(document.querySelectorAll<HTMLElement>('[data-feed-row]'));
      cardA = cards.find(card => card.textContent?.includes('src/a.rs'));
      cardB = cards.find(card => card.textContent?.includes('src/b.rs'));
      expect(
        cardA?.querySelector<HTMLElement>('[data-testid="activity-file-link"]')?.dataset[
          'filePath'
        ],
        `log: ${logPath}`,
      ).toBe('src/a.rs');
      expect(
        cardB?.querySelector('[data-testid="activity-file-link"]'),
        `log: ${logPath}`,
      ).toBeNull();
    });

    emit?.(restAheadB);
    emit?.(createActivityLinkSpansEvent('src/b.rs', timestampSpansB));

    await waitFor(() => {
      const currentCardB = Array.from(
        document.querySelectorAll<HTMLElement>('[data-feed-row]'),
      ).find(card => card.textContent?.includes('src/b.rs'));
      expect(
        currentCardB?.querySelector<HTMLElement>('[data-testid="activity-file-link"]')?.dataset[
          'filePath'
        ],
        `log: ${logPath}`,
      ).toBe('src/b.rs');
      cardB = currentCardB;
    });
    const linkA = cardA?.querySelector<HTMLElement>('[data-testid="activity-file-link"]');
    const linkB = cardB?.querySelector<HTMLElement>('[data-testid="activity-file-link"]');
    appendTestLog(logPath, [
      `raw_timestamps=${timestampA}<${timestampSpansA}<${timestampB}`,
      `activity_a_target=${linkA?.dataset['filePath'] ?? 'missing'}`,
      `activity_b_target=${linkB?.dataset['filePath'] ?? 'missing'}`,
    ]);

    expect(linkA?.dataset['filePath'], `log: ${logPath}`).toBe('src/a.rs');
    expect(linkB?.dataset['filePath'], `log: ${logPath}`).toBe('src/b.rs');
  });

  it('does not duplicate a hydrated log when the SSE replay delivers the same record', async () => {
    const logPath = writeTestLog(
      'activity-timeline-wrapper-dedupes-hydrated-log-replay',
      [
        'initial_event=durable timeline log projected as orchestration/session_log_info',
        'live_event=SSE log replay with the same session, timestamp, and message',
        'expected=the activity view model keeps one card for the same recorded activity',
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
      <ActivityFeed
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
        initialEventsOwnerSessionId="session-live-1"
        subscribeToSessionEvents={subscribeToSessionEvents}
      />
    ));

    await waitFor(() => {
      expect(
        document
          .querySelector('[data-testid="activity-timeline"]')
          ?.getAttribute('data-card-count'),
        `log: ${logPath}`,
      ).toBe('1');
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
        document
          .querySelector('[data-testid="activity-timeline"]')
          ?.getAttribute('data-card-count'),
        `log: ${logPath}`,
      ).toBe('1');
    });
  });

  it("passes the session's owner to the feed: an unattributed input is not the viewer's (FST-1)", async () => {
    const logPath = writeTestLog(
      'activity-feed-owner-is-a-participant',
      [
        'initial_event=one user_input with no user_id and no user_name',
        'expected=owned by another account: an operator row (Unknown); owned by the viewer: self',
      ].join('\n'),
    );
    const authorOf = async (owner: string) => {
      render(() => (
        <ActivityFeed
          sessionId="session-owner-1"
          initialEvents={[
            {
              type: 'user_input',
              content: 'Skip the slow suite',
              input_type: 'text',
              timestamp: 1783347648742,
            } as unknown as SessionEvent,
          ]}
          initialEventsOwnerSessionId="session-owner-1"
          subscribeToSessionEvents={() => () => undefined}
          self={{ id: 'acct-viewer-01', name: 'Sam Rivera' }}
          owner={owner}
        />
      ));
      const row = await waitFor(() => {
        const found = document.querySelector('[data-feed-row][data-author]');
        expect(found, `log: ${logPath}`).not.toBeNull();
        return found!;
      });
      const author = row.getAttribute('data-author');
      cleanup();
      return author;
    };
    expect(await authorOf('acct-alice-7f3a'), `log: ${logPath}`).toBe('operator');
    expect(await authorOf('acct-viewer-01'), `log: ${logPath}`).toBe('self');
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
      <ActivityFeed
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

  it('shows queued instructions as pending rows at the end of the feed until they are taken (CARD-33)', async () => {
    const logPath = writeTestLog(
      'activity-timeline-wrapper-queued-instructions',
      [
        'session_status=running',
        'queued=two instructions sent while the agent worked',
        'expected=two pending rows after the feed rows, in order; the taken one leaves',
      ].join('\n'),
    );
    const subscribeToSessionEvents = vi.fn(() => () => undefined);
    const [queued, setQueued] = createSignal([
      { id: 'queued-1', text: 'Also update the changelog' },
      { id: 'queued-2', text: 'Then commit' },
    ]);

    render(() => (
      <ActivityFeed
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
        queuedInstructions={queued()}
      />
    ));

    await waitFor(() => {
      expect(
        document.querySelector('[data-testid="command-display"]'),
        `log: ${logPath}`,
      ).not.toBeNull();
    });
    const rows = () => [
      ...document.querySelectorAll<HTMLElement>('[data-testid="activity-queued-instruction"]'),
    ];
    expect(
      rows().map(row => row.textContent),
      `log: ${logPath}`,
    ).toEqual(['QueuedAlso update the changelog', 'QueuedThen commit']);
    expect(rows().every(row => row.hasAttribute('data-pending'))).toBe(true);
    // One live region announces them, not one per row.
    expect(
      document.querySelectorAll('[data-testid="activity-queued-instructions"][role="status"]'),
    ).toHaveLength(1);
    expect(rows().some(row => row.hasAttribute('role'))).toBe(false);
    // At the end of the feed: after its last row.
    const lastFeedRow = document.querySelector('[data-testid="command-display"]')!;
    expect(
      lastFeedRow.compareDocumentPosition(rows()[0]!) & Node.DOCUMENT_POSITION_FOLLOWING,
      `log: ${logPath}`,
    ).toBeTruthy();

    // The agent took the first: its row goes.
    setQueued(current => current.slice(1));
    expect(
      rows().map(row => row.textContent),
      `log: ${logPath}`,
    ).toEqual(['QueuedThen commit']);
    setQueued([]);
    expect(rows(), `log: ${logPath}`).toHaveLength(0);
    // The live region stays mounted, empty: the next queued row is announced
    // (a region inserted with its content generally is not).
    const region = document.querySelector('[data-testid="activity-queued-instructions"]');
    expect(region?.getAttribute('role'), `log: ${logPath}`).toBe('status');
    expect(region?.textContent, `log: ${logPath}`).toBe('');
    setQueued([{ id: 'queued-3', text: 'And push' }]);
    expect(
      document.querySelector('[data-testid="activity-queued-instructions"]'),
      `log: ${logPath}`,
    ).toBe(region);
    expect(rows().map(row => row.textContent)).toEqual(['QueuedAnd push']);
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
        <ActivityFeed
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
      <ActivityFeed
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
      <ActivityFeed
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
      <ActivityFeed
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
        'update_order=session-new id first, session-new events later',
        'late_old_event=status failed',
        'expected=old hydration is rejected and the new session remains live',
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
    const addCardSpy = vi.spyOn(ActivityTimelineVM.prototype, 'addCard');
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
      <ActivityFeed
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
        { replayRecentEvents: true },
      );
    });

    const oldTimelineVM = addCardSpy.mock.contexts[0] as ActivityTimelineVM;
    oldTimelineVM.updateScrollPosition(100, 800);
    await waitFor(() => {
      expect(
        document.querySelector('[data-testid="jump-to-latest-button"]'),
        `log: ${logPath}`,
      ).not.toBeNull();
    });
    expect(oldTimelineVM.scrollPosition, `log: ${logPath}`).toBe(100);
    expect(oldTimelineVM.maxScrollPosition, `log: ${logPath}`).toBe(800);
    expect(oldTimelineVM.isAutoFollowing, `log: ${logPath}`).toBe(false);

    setSessionId('session-new');

    await waitFor(() => {
      expect(document.body.textContent, `log: ${logPath}`).not.toContain('old-command-marker');
      expect(
        document
          .querySelector('[data-testid="activity-timeline"]')
          ?.getAttribute('data-card-count'),
        `log: ${logPath}`,
      ).toBe('0');
      expect(unsubscribers.get('session-old'), `log: ${logPath}`).toHaveBeenCalledOnce();
    });

    setEvents([
      {
        type: 'tool_execution',
        sessionId: 'session-new',
        tool_name: 'bash',
        tool_args: { command: 'new-command-marker' },
        ts: new Date().toISOString(),
      } as SessionEvent,
    ]);

    await waitFor(() => {
      expect(document.body.textContent, `log: ${logPath}`).not.toContain('old-command-marker');
      expect(document.body.textContent, `log: ${logPath}`).toContain('new-command-marker');
      expect(unsubscribers.get('session-old'), `log: ${logPath}`).toHaveBeenCalledOnce();
      expect(
        document.querySelector('[data-testid="hero-stop-button"]'),
        `log: ${logPath}`,
      ).not.toBeNull();
    });

    const newTimelineVM = addCardSpy.mock.contexts.find(instance => instance !== oldTimelineVM) as
      | ActivityTimelineVM
      | undefined;
    expect(newTimelineVM, `log: ${logPath}`).toBeDefined();
    expect(newTimelineVM, `log: ${logPath}`).not.toBe(oldTimelineVM);
    expect(newTimelineVM?.scrollPosition, `log: ${logPath}`).toBe(0);
    expect(newTimelineVM?.maxScrollPosition, `log: ${logPath}`).toBe(0);
    expect(newTimelineVM?.isAutoFollowing, `log: ${logPath}`).toBe(true);
    expect(
      document.querySelector('[data-testid="jump-to-latest-button"]'),
      `log: ${logPath}`,
    ).toBeNull();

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
      `vm_replaced=${String(newTimelineVM !== oldTimelineVM)}`,
      `old_scroll=${oldTimelineVM.scrollPosition}/${oldTimelineVM.maxScrollPosition}`,
      `new_scroll=${newTimelineVM?.scrollPosition ?? 'missing'}/${newTimelineVM?.maxScrollPosition ?? 'missing'}`,
      `new_auto_follow=${String(newTimelineVM?.isAutoFollowing)}`,
    ]);
  });

  it('clears route-owned hydration when the focused session is deselected', async () => {
    const logPath = writeTestLog(
      'activity-timeline-wrapper-session-deselection-ownership',
      [
        'transition=session-a -> undefined',
        'resource_state=session-a events and owner remain published',
        'expected=deselected route wrapper renders an empty replacement VM',
      ].join('\n'),
    );
    const unsubscribe = vi.fn();
    const subscribeToSessionEvents = vi.fn(() => unsubscribe);
    const [sessionId, setSessionId] = createSignal<string | undefined>('session-a');

    render(() => (
      <ActivityFeed
        sessionId={sessionId()}
        initialEvents={[
          {
            type: 'thinking',
            sessionId: 'session-a',
            thought: 'Session A deselection marker',
            ts: '2026-07-16T12:40:00.000Z',
          } as SessionEvent,
        ]}
        initialEventsOwnerSessionId="session-a"
        subscribeToSessionEvents={subscribeToSessionEvents}
      />
    ));

    await waitFor(() => {
      expect(document.body.textContent, `log: ${logPath}`).toContain(
        'Session A deselection marker',
      );
    });

    setSessionId(undefined);
    await waitFor(() => {
      expect(document.body.textContent, `log: ${logPath}`).not.toContain(
        'Session A deselection marker',
      );
      expect(
        document
          .querySelector('[data-testid="activity-timeline"]')
          ?.getAttribute('data-card-count'),
        `log: ${logPath}`,
      ).toBe('0');
      expect(unsubscribe, `log: ${logPath}`).toHaveBeenCalledOnce();
    });
    appendTestLog(logPath, [
      `card_count=${document
        .querySelector('[data-testid="activity-timeline"]')
        ?.getAttribute('data-card-count')}`,
      `unsubscribe_calls=${unsubscribe.mock.calls.length}`,
    ]);
  });

  it('rejects an all-unowned stale hydration batch until its owner matches', async () => {
    const logPath = writeTestLog(
      'activity-timeline-wrapper-all-unowned-batch-ownership',
      [
        'transition=session-a -> session-b',
        'stale_batch=thinking event without any session identifier, owner=session-a',
        'expected=session-b stays empty until owner=session-b is published',
      ].join('\n'),
    );
    const subscribeToSessionEvents = vi.fn(() => () => undefined);
    const unownedSessionAEvent = {
      type: 'thinking',
      thought: 'Unowned stale Session A route marker',
      ts: '2026-07-16T12:45:00.000Z',
    } as SessionEvent;
    const unownedSessionBEvent = {
      type: 'thinking',
      thought: 'Authoritatively owned Session B route marker',
      ts: '2026-07-16T12:45:01.000Z',
    } as SessionEvent;
    const [sessionId, setSessionId] = createSignal<string | undefined>('session-a');
    const [events, setEvents] = createSignal<SessionEvent[]>([unownedSessionAEvent]);
    const [ownerSessionId, setOwnerSessionId] = createSignal<string | undefined>('session-a');

    render(() => (
      <ActivityFeed
        sessionId={sessionId()}
        initialEvents={events}
        initialEventsOwnerSessionId={ownerSessionId}
        subscribeToSessionEvents={subscribeToSessionEvents}
      />
    ));

    await waitFor(() => {
      expect(document.body.textContent, `log: ${logPath}`).toContain(
        'Unowned stale Session A route marker',
      );
    });

    setSessionId('session-b');
    await waitFor(() => {
      expect(document.body.textContent, `log: ${logPath}`).not.toContain(
        'Unowned stale Session A route marker',
      );
      expect(
        document
          .querySelector('[data-testid="activity-timeline"]')
          ?.getAttribute('data-card-count'),
        `log: ${logPath}`,
      ).toBe('0');
    });

    setEvents([{ ...unownedSessionAEvent, thought: 'Republished stale A route marker' }]);
    await waitFor(() => {
      expect(document.body.textContent, `log: ${logPath}`).not.toContain(
        'Republished stale A route marker',
      );
      expect(
        document
          .querySelector('[data-testid="activity-timeline"]')
          ?.getAttribute('data-card-count'),
        `log: ${logPath}`,
      ).toBe('0');
    });

    setEvents([unownedSessionBEvent]);
    setOwnerSessionId('session-b');
    await waitFor(() => {
      expect(document.body.textContent, `log: ${logPath}`).toContain(
        'Authoritatively owned Session B route marker',
      );
      expect(document.body.textContent, `log: ${logPath}`).not.toContain(
        'Republished stale A route marker',
      );
    });
    appendTestLog(logPath, [
      `subscribe_calls=${subscribeToSessionEvents.mock.calls.length}`,
      `visible_b=${String(
        document.body.textContent?.includes('Authoritatively owned Session B route marker'),
      )}`,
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
      <ActivityFeed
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
      <ActivityFeed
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
        // Detailed: one row per call, a branch point between them.
        verbosity={2}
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

  it('keeps an agent question and its answer controls one row: fork points only between rows, the feed isolated', async () => {
    // The operator (2026-11-25): the "fork here" UI appeared on the line
    // between a question's choices and its submit button. A question is one
    // feed row; the branch points stand between top-level rows only.
    const sessionId = 'session-question-row';
    render(() => (
      <ActivityFeed
        sessionId={sessionId}
        sessionStatus="running"
        initialEvents={[
          {
            type: 'tool_execution',
            sessionId,
            tool_name: 'bash',
            tool_args: { command: 'printf before' },
            ts: '2026-07-13T20:00:01.000Z',
          } as SessionEvent,
          {
            type: 'agent_question',
            sessionId,
            request: 'q-release',
            kind: 'single_choice',
            prompt: 'Tag v0.4.0 now, or wait?',
            options: [
              { id: 'tag', label: 'Tag now' },
              { id: 'wait', label: 'Wait', recommended: true },
            ],
            ts: '2026-07-13T20:00:02.000Z',
          } as unknown as SessionEvent,
          {
            type: 'tool_execution',
            sessionId,
            tool_name: 'bash',
            tool_args: { command: 'printf after' },
            ts: '2026-07-13T20:00:03.000Z',
          } as SessionEvent,
        ]}
        subscribeToSessionEvents={() => vi.fn()}
        verbosity={2}
        onBranch={() => {}}
        onAnswerQuestion={async () => {}}
      />
    ));

    const card = await waitFor(() => {
      const element = document.querySelector<HTMLElement>(
        '.af-page-card[data-card-type="agent-question"]',
      );
      expect(element).not.toBeNull();
      expect(element!.textContent).toContain('Tag v0.4.0 now, or wait?');
      expect(element!.textContent).toContain('Tag now');
      return element!;
    });
    const points = [...document.querySelectorAll('[data-testid="branch-insertion-point"]')];
    expect(points.length).toBeGreaterThan(0);
    // None inside the question: its prompt, choices and actions are one unit.
    expect(card.querySelector('[data-testid="branch-insertion-point"]')).toBeNull();
    // Each point is a sibling of the top-level rows, never inside a row.
    for (const point of points) expect(point.closest('[data-card-id], .af-page-card')).toBeNull();
    // The feed is its own stacking context: its fork points (z-20) cannot
    // paint or take the pointer over what the page lays over the feed (the
    // open question strip). jsdom has no hit testing; Storybook checks it.
    expect(document.querySelector('[data-testid="activity-timeline"]')!.classList).toContain(
      'isolate',
    );
  });

  it("gives the host-owned pending fork its slot after its card (the composer's place), the rows past it dimmed, none once cleared", async () => {
    const [forkCardId, setForkCardId] = createSignal<string | null>(null);
    const slots: (ForkSlot | null)[] = [];
    const call = (command: string, second: number) =>
      ({
        type: 'tool_execution',
        sessionId: 'session-fork-marker',
        tool_name: 'bash',
        tool_args: { command },
        ts: `2026-07-13T20:00:0${second}.000Z`,
      }) as SessionEvent;

    render(() => (
      <ActivityFeed
        sessionId="session-fork-marker"
        sessionStatus="completed"
        initialEvents={[call('printf one', 1), call('printf two', 2), call('printf three', 3)]}
        subscribeToSessionEvents={() => vi.fn()}
        verbosity={2}
        onBranch={() => {}}
        forkCardId={forkCardId()}
        onForkSlot={slot => slots.push(slot)}
      />
    ));

    let ids: string[] = [];
    await waitFor(() => {
      ids = [...document.querySelectorAll<HTMLElement>('[data-card-id]')].map(
        card => card.dataset['cardId'] ?? '',
      );
      expect(ids).toHaveLength(3);
    });
    const slotElements = () =>
      document.querySelectorAll<HTMLElement>('[data-testid="fork-composer-slot"]');
    const dimmedCount = () => document.querySelectorAll('[data-dimmed]').length;
    expect(slotElements()).toHaveLength(0);
    expect(dimmedCount()).toBe(0);

    // After the first card: the slot stands where its point was, two rows past it.
    setForkCardId(ids[0]!);
    await waitFor(() => expect(slotElements()).toHaveLength(1));
    expect(dimmedCount()).toBe(2);
    expect(
      document.querySelector('[data-testid="branch-insertion-point"][data-position="1"]'),
    ).toBeNull();
    const first = slots.at(-1)!;
    expect(first.element).toBe(slotElements()[0]);
    expect(first.edge()).toBe('inline');
    expect(first.at).toMatch(/^\d{2}:\d{2}$/);
    // The slot is before the second row, in the feed's list (sticky in the scroller).
    const second = document.querySelector<HTMLElement>(`[data-card-id="${ids[1]}"]`)!;
    expect(
      first.element.compareDocumentPosition(second) & Node.DOCUMENT_POSITION_FOLLOWING,
    ).toBeTruthy();

    // Moved after the second: one slot, one row past it; the host hears the new one.
    setForkCardId(ids[1]!);
    await waitFor(() => expect(dimmedCount()).toBe(1));
    expect(slotElements()).toHaveLength(1);
    expect(slots.at(-1)).not.toBe(first);
    expect(slots.at(-1)?.element).toBe(slotElements()[0]);

    // Cleared by the host: no slot (reported as null), nothing dimmed.
    setForkCardId(null);
    await waitFor(() => expect(slotElements()).toHaveLength(0));
    expect(slots.at(-1)).toBeNull();
    expect(dimmedCount()).toBe(0);
  });

  it('starts route-owned timeline hydration and SSE subscriptions from client render effects', () => {
    const sourcePath = resolve(process.cwd(), 'src/components/task-details/ActivityFeed.tsx');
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
