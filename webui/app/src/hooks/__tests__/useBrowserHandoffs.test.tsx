/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * BRW-AREQ2 in the WebUI, end to end through the REAL `useBrowserHandoffs`
 * hook (its default fetcher and responder) and the REAL `BrowserHandoffCard`.
 * Only `fetch` is faked: a small in-memory daemon that answers the
 * operator-role listing and `/respond`, refusing an answer it is told to (403,
 * as the daemon refuses one without the person's credential). Each test
 * asserts what the "daemon" received, not only what the card shows.
 */

import { afterEach, describe, expect, it } from 'vitest';
import { cleanup, fireEvent, render, screen, waitFor } from '@solidjs/testing-library';

import { BrowserHandoffInbox } from '../../components/inbox/BrowserHandoffInbox';
import type { RoutedNotification } from '@agent-harbor/webui-shared/viewmodel/browser-handoff-vm';

const SECRET_VIEW =
  'http://127.0.0.1:45678/handoff/aabbccddeeff00112233445566778899aabbccddeeff00112233445566778899';

function handoff(id: string, patch: Partial<RoutedNotification> = {}): RoutedNotification {
  return {
    id,
    kind: 'AutomationCaptcha',
    state: 'awaiting_response',
    created_at: '2026-11-14T10:00:00Z',
    payload: {
      title: `Bot check ${id}`,
      extras: {
        answer_by: 'person',
        visual_handoff_url: SECRET_VIEW,
        handoff: { site: 'shop.example.test', profile: 'acme' },
      },
    },
    ...patch,
  };
}

class FakeDaemon {
  rows: RoutedNotification[] = [];
  listUrls: string[] = [];
  answers: { url: string; init: RequestInit }[] = [];
  refuse = false;

  fetch: typeof fetch = async (input, init) => {
    const url = String(input);
    if (url.startsWith('/api/v1/notifications?')) {
      this.listUrls.push(url);
      return new Response(JSON.stringify(this.rows), { status: 200 });
    }
    const respond = /^\/api\/v1\/notifications\/([^/]+)\/respond$/.exec(url);
    if (respond && init?.method === 'POST') {
      this.answers.push({ url, init });
      if (this.refuse) return new Response('person credential required', { status: 403 });
      this.rows = this.rows.filter(row => row.id !== decodeURIComponent(respond[1]!));
      return new Response(null, { status: 204 });
    }
    return new Response('not found', { status: 404 });
  };
}

afterEach(cleanup);

describe('useBrowserHandoffs + BrowserHandoffCard', () => {
  it('lists the operator role and shows only pending person-answered handoffs', async () => {
    const daemon = new FakeDaemon();
    daemon.rows = [
      handoff('a'),
      handoff('b', { state: 'completed' }),
      handoff('c', { kind: 'SessionFinished' }),
    ];
    render(() => <BrowserHandoffInbox pollMs={0} fetch={daemon.fetch} />);
    await waitFor(() => expect(screen.getAllByTestId('browser-handoff-item')).toHaveLength(1));
    const kinds =
      'AutomationCaptcha,AutomationTwoFactor,AutomationLoginExpired,AutomationAttention';
    expect(daemon.listUrls).toEqual([
      `/api/v1/notifications?recipient_role=operator&open=true&limit=100&kind=${kinds}`,
      `/api/v1/notifications?recipient_role=operator&limit=20&kind=${kinds}`,
    ]);
    expect(screen.getByTestId('browser-handoff-title').textContent).toBe('Bot check a');
    expect(screen.getByTestId('browser-handoff-site').textContent).toContain('shop.example.test');
  });

  it('links the daemon-proxied view and never the loopback URL', async () => {
    const daemon = new FakeDaemon();
    daemon.rows = [handoff('a')];
    const { container } = render(() => <BrowserHandoffInbox pollMs={0} fetch={daemon.fetch} />);
    const open = await screen.findByTestId('browser-handoff-open');
    expect(open.getAttribute('href')).toBe('/api/v1/notifications/a/remote-view');
    expect(open.getAttribute('target')).toBe('_blank');
    expect(open.getAttribute('rel')).toBe('noopener noreferrer');
    expect(container.innerHTML).not.toContain('127.0.0.1');
    expect(container.innerHTML).not.toContain('/handoff/');
  });

  it('sends Done and Decline as same-origin selections and drops the answered card', async () => {
    const daemon = new FakeDaemon();
    daemon.rows = [handoff('a'), handoff('b', { created_at: '2026-11-14T11:00:00Z' })];
    render(() => <BrowserHandoffInbox pollMs={0} fetch={daemon.fetch} />);
    await waitFor(() => expect(screen.getAllByTestId('browser-handoff-item')).toHaveLength(2));
    fireEvent.click(screen.getAllByTestId('browser-handoff-done')[0]!);
    await waitFor(() => expect(screen.getAllByTestId('browser-handoff-item')).toHaveLength(1));
    fireEvent.click(screen.getByTestId('browser-handoff-decline'));
    await waitFor(() => expect(screen.queryByTestId('browser-handoff-item')).toBeNull());
    expect(daemon.answers.map(a => [a.url, JSON.parse(String(a.init.body))])).toEqual([
      ['/api/v1/notifications/b/respond', { kind: 'selection', choice_id: 'done' }],
      ['/api/v1/notifications/a/respond', { kind: 'selection', choice_id: 'decline' }],
    ]);
    for (const answer of daemon.answers) {
      expect(answer.init.credentials).toBe('same-origin');
    }
  });

  it('shows a refusal and keeps the handoff open', async () => {
    const daemon = new FakeDaemon();
    daemon.rows = [handoff('a')];
    daemon.refuse = true;
    render(() => <BrowserHandoffInbox pollMs={0} fetch={daemon.fetch} />);
    fireEvent.click(await screen.findByTestId('browser-handoff-done'));
    expect((await screen.findByTestId('browser-handoff-error')).textContent).toMatch(/refused/);
    expect(screen.getAllByTestId('browser-handoff-item')).toHaveLength(1);
  });

  it('renders nothing while no handoff waits', async () => {
    const daemon = new FakeDaemon();
    render(() => <BrowserHandoffInbox pollMs={0} fetch={daemon.fetch} />);
    await waitFor(() => expect(daemon.listUrls).toHaveLength(2));
    expect(screen.queryByTestId('browser-handoffs')).toBeNull();
  });

  it("shows a pending handoff's timings: requested, waiting, taken over, person's time", async () => {
    const daemon = new FakeDaemon();
    const now = () => new Date('2026-11-14T10:05:00Z');
    const measured = (patch: Record<string, unknown>) => ({
      site: 'shop.example.test',
      profile: 'acme',
      challenge_raised_at: '2026-11-14T10:00:00Z',
      ...patch,
    });
    daemon.rows = [
      handoff('waiting', {
        payload: {
          title: 'Waiting',
          extras: { answer_by: 'person', handoff: measured({}) },
        },
      }),
    ];
    const { unmount } = render(() => (
      <BrowserHandoffInbox pollMs={0} fetch={daemon.fetch} now={now} />
    ));
    await screen.findByTestId('browser-handoff-timings');
    expect(screen.getByTestId('browser-handoff-timing-requested').textContent).toContain(
      'waiting 5 min',
    );
    expect(screen.queryByTestId('browser-handoff-timing-taken_over')).toBeNull();
    unmount();

    daemon.rows = [
      handoff('taken', {
        payload: {
          title: 'Taken over',
          extras: {
            answer_by: 'person',
            handoff: measured({
              taken_over_at: '2026-11-14T10:01:30Z',
              takeover_via: 'remote_view',
              challenge_to_takeover_secs: 90,
            }),
          },
        },
      }),
    ];
    render(() => <BrowserHandoffInbox pollMs={0} fetch={daemon.fetch} now={now} />);
    await screen.findByTestId('browser-handoff-timing-taken_over');
    expect(screen.getByTestId('browser-handoff-timing-taken_over').textContent).toBe(
      'after 1 min 30 s (in the live view)',
    );
    expect(screen.getByTestId('browser-handoff-timing-person').textContent).toBe(
      '3 min 30 s so far',
    );
    expect(screen.getByTestId('browser-handoff-timing-requested').textContent).not.toContain(
      'waiting',
    );
  });

  it("lists the day's finished handoffs with their final timings and completion", async () => {
    const daemon = new FakeDaemon();
    const now = () => new Date('2026-11-14T12:00:00Z');
    daemon.rows = [
      handoff('finished', {
        state: 'completed',
        payload: {
          title: 'Solved the bot check',
          extras: {
            answer_by: 'person',
            handoff: {
              site: 'shop.example.test',
              challenge_raised_at: '2026-11-14T10:00:00Z',
              taken_over_at: '2026-11-14T10:00:45Z',
              takeover_via: 'remote_view',
              finished_at: '2026-11-14T10:04:45Z',
              outcome: 'done',
              completed: true,
              challenge_to_takeover_secs: 45,
              person_secs: 240,
            },
          },
        },
      }),
      handoff('yesterday', {
        state: 'completed',
        payload: {
          title: 'Too old',
          extras: {
            answer_by: 'person',
            handoff: {
              challenge_raised_at: '2026-11-12T10:00:00Z',
              finished_at: '2026-11-12T10:01:00Z',
              outcome: 'declined',
            },
          },
        },
      }),
    ];
    render(() => <BrowserHandoffInbox pollMs={0} fetch={daemon.fetch} now={now} />);
    const items = await screen.findAllByTestId('browser-handoff-recent-item');
    expect(items).toHaveLength(1);
    expect(screen.queryByTestId('browser-handoff-item')).toBeNull();
    const recent = screen.getByTestId('browser-handoff-recent-timings');
    expect(
      recent.querySelector('[data-testid="browser-handoff-timing-taken_over"]')?.textContent,
    ).toBe('after 45 s (in the live view)');
    expect(recent.querySelector('[data-testid="browser-handoff-timing-person"]')?.textContent).toBe(
      '4 min',
    );
    expect(
      recent.querySelector('[data-testid="browser-handoff-timing-finished"]')?.textContent,
    ).toBe('Done after 4 min 45 s · flow completed');
  });
});
