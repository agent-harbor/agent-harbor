/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * A call after it ended (WebUI-PRD.md WCALL-AREQ7, "afterwards: its
 * transcript, its brief and its verdict review"): its facts; its verdict,
 * rendered from Markdown with its headings under the page's, and a verdict
 * still to confirm answered with Confirm, Edit and Discard; its brief, also
 * rendered; then its transcript's turns by speaker. An unanswered call says it
 * has no transcript. Mocks: the stand-in's records (stand-ins/calls.ts), as
 * the stories use them.
 */

import { afterEach, describe, expect, it } from 'vitest';
import { cleanup, fireEvent, render, screen, waitFor, within } from '@solidjs/testing-library';

import { STORY_CALL_RECORDS } from '~/stand-ins/calls';
import { CallRecord } from '../CallRecord';

afterEach(cleanup);

const byId = (id: string) => STORY_CALL_RECORDS.find(r => r.recordId === id)!;
const at = (date: Date) => date.toISOString().slice(0, 16);

describe('CallRecord (WCALL-AREQ7)', () => {
  it('shows an answered call: facts, then verdict, brief and transcript by speaker', () => {
    render(() => <CallRecord record={byId('urgent-answered')} formatTime={at} />);
    expect(screen.getByTestId('call-record-facts').textContent).toBe(
      '2026-12-10T09:40 · Answered from Firefox on Linux · 4 min 30 s',
    );
    const verdict = screen.getByTestId('call-verdict');
    expect(within(verdict).getByTestId('call-verdict-state').textContent).toBe('Confirmed');
    expect(within(verdict).getByTestId('call-verdict-confidence').textContent).toContain(
      'Low confidence · turns 1, 3',
    );
    expect(screen.queryByTestId('call-verdict-confirm')).toBeNull();
    // A plain selector: role queries walk the whole tree and are slow in jsdom.
    const sections = [
      ...screen.getByTestId('call-record').querySelectorAll(':scope > section[aria-label]'),
    ].map(section => section.getAttribute('aria-label'));
    expect(sections).toEqual(['Verdict', 'Brief', 'Transcript']);
    const turns = screen.getAllByTestId('call-record-turn');
    expect(turns.map(t => t.dataset['role'])).toEqual(['assistant', 'user', 'assistant', 'user']);
    expect(turns[1]!.textContent).toContain('You');
    expect(turns[0]!.textContent).toContain('Harbor');
  });

  it('renders the verdict and the brief from Markdown, their headings under the page h2', () => {
    render(() => <CallRecord record={byId('urgent-answered')} />);
    for (const testId of ['call-verdict-text', 'call-record-brief']) {
      const shown = screen.getByTestId(testId);
      expect(shown.textContent).not.toContain('#');
      expect(shown.querySelector('h1, h2')).toBeNull();
    }
    expect(screen.getByTestId('call-verdict-text').querySelector('h3')?.textContent).toBe(
      'Verdict',
    );
    expect(screen.getByTestId('call-record-brief').querySelector('h3')?.textContent).toBe(
      'Call brief: A force-push to dev',
    );
  });

  it('offers a verdict to confirm with Confirm, Edit and Discard, and answers it', async () => {
    const answers: string[] = [];
    render(() => (
      <CallRecord
        record={byId('request-answered')}
        onAnswerVerdict={(n, action, text) => {
          answers.push(`${n} ${action}${text === undefined ? '' : ` ${text}`}`);
          return Promise.resolve();
        }}
      />
    ));
    expect(screen.getByTestId('call-verdict-text').textContent).toContain('Promote agents');
    expect(screen.getByTestId('call-verdict-discard')).toBeTruthy();
    fireEvent.click(screen.getByTestId('call-verdict-edit'));
    fireEvent.input(screen.getByTestId('call-verdict-editor'), {
      target: { value: 'Promote agents on Monday.' },
    });
    fireEvent.click(screen.getByTestId('call-verdict-confirm'));
    await waitFor(() => expect(answers).toEqual(['1 confirm Promote agents on Monday.']));
  });

  it('says a verdict is to confirm where it cannot be answered, and shows a refusal', () => {
    render(() => (
      <CallRecord record={byId('request-answered')} verdictError="the hub forgot the call" />
    ));
    expect(screen.getByTestId('call-verdict-state').textContent).toBe('To confirm');
    expect(screen.queryByTestId('call-verdict-confirm')).toBeNull();
    expect(screen.getByTestId('call-verdict-error').textContent).toBe(
      'Could not answer the verdict: the hub forgot the call',
    );
  });

  it('says an unanswered call has no transcript, and shows no brief it does not have', () => {
    render(() => <CallRecord record={byId('request-unanswered')} />);
    expect(screen.getByTestId('call-record-transcript').textContent).toContain(
      'No transcript: the call was not answered.',
    );
    expect(screen.getByTestId('call-record-verdicts').textContent).toContain(
      'No verdict was written.',
    );
    expect(screen.queryByTestId('call-record-brief')).toBeNull();
  });
});
