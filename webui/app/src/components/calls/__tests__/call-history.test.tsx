/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The call history's page content (WebUI-PRD.md WCALL-AREQ7): urgent calls apart
 * from call requests, each row's facts and its link to `/calls/{id}`, the "was
 * this urgent?" question with its two answers, a given mark in words, and an
 * empty group's line. Mocks: the stand-in's records (stand-ins/calls.ts), as the
 * stories use them; the hub's side is tested in ah-rest-server.
 */

import { afterEach, describe, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen, within } from '@solidjs/testing-library';

import { callHistory } from '~/lib/voice/calls/history';
import { STORY_CALL_RECORDS } from '~/stand-ins/calls';
import { CallHistory } from '../CallHistory';

afterEach(cleanup);

const at = (date: Date) => date.toISOString().slice(0, 16);

describe('CallHistory (WCALL-AREQ7)', () => {
  it('lists urgent calls apart from call requests, each with its facts and its page', () => {
    render(() => (
      <CallHistory history={callHistory(STORY_CALL_RECORDS)} onMark={() => {}} formatTime={at} />
    ));
    const urgent = within(screen.getByTestId('call-history-urgent'));
    const requests = within(screen.getByTestId('call-history-requests'));
    expect(urgent.getAllByTestId('call-history-row').map(row => row.dataset['id'])).toEqual([
      'urgent-answered',
      'urgent-marked',
      'urgent-declined',
    ]);
    expect(requests.getAllByTestId('call-history-row')).toHaveLength(2);
    const first = urgent.getAllByTestId('call-history-row')[0]!;
    expect(first.textContent).toContain('2026-12-10T09:40 · It starts in ten minutes.');
    expect(within(first).getByTestId('call-history-facts').textContent).toBe(
      'Answered · Duration 4:30 · 1 decision · Verdict: Confirmed',
    );
    expect(within(first).getByRole('link').getAttribute('href')).toBe('/calls/urgent-answered');
  });

  it('asks "was this urgent?" where it should, and hands the answer on', () => {
    const onMark = vi.fn();
    render(() => <CallHistory history={callHistory(STORY_CALL_RECORDS)} onMark={onMark} />);
    const asks = screen.getAllByTestId('call-history-ask-mark');
    expect(asks).toHaveLength(1);
    fireEvent.click(within(asks[0]!).getByRole('button', { name: 'No' }));
    expect(onMark).toHaveBeenCalledWith('urgent-answered', 'no');
    expect(screen.getByTestId('call-history-mark').textContent).toBe('You marked it not urgent');
  });

  it('says so in one line when there are no calls, and per group when one is empty', () => {
    render(() => <CallHistory history={{ urgent: [], requests: [] }} onMark={() => {}} />);
    expect(screen.getByTestId('call-history-empty').textContent).toBe('No calls yet.');
    expect(screen.queryByTestId('call-history-urgent')).toBeNull();
    cleanup();
    const requestsOnly = callHistory(STORY_CALL_RECORDS.filter(r => r.kind === 'call_request'));
    render(() => <CallHistory history={requestsOnly} onMark={() => {}} />);
    expect(screen.getByText('No urgent calls yet.')).toBeTruthy();
  });

  it('makes a verdict to confirm stand out, apart from the facts', () => {
    render(() => <CallHistory history={callHistory(STORY_CALL_RECORDS)} onMark={() => {}} />);
    const row = screen
      .getAllByTestId('call-history-row')
      .find(r => r.dataset['id'] === 'request-answered')!;
    expect(within(row).getByTestId('call-history-to-confirm').textContent).toContain(
      'Verdict to confirm',
    );
    expect(within(row).getByTestId('call-history-facts').textContent).not.toContain('Verdict');
  });
});
