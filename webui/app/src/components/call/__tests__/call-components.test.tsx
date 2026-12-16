/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * VUC-D1.6: the incoming-call and call-panel components of the staged call
 * (Voice-Channel.md, "WebUI And Desktop Voice Surfaces"). Props only: no
 * audio, no network.
 */

import { afterEach, describe, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen } from '@solidjs/testing-library';
import { IncomingCall } from '../IncomingCall';
import { CallPanel, type CallPanelEntry } from '../CallPanel';

afterEach(cleanup);

const ring = {
  call_id: 'call-1',
  title: 'The voice talker redeploy has queued',
  situation: 'Infra PR 2492 has queued on CI.',
  why_now: 'The study waits on it.',
  talker: 'minicpm' as const,
};

describe('IncomingCall', () => {
  it('an urgent call rings with why now first, and Answer, Decline, Later, Text me instead', () => {
    const on = { answer: vi.fn(), decline: vi.fn(), later: vi.fn(), textMe: vi.fn() };
    render(() => <IncomingCall kind="urgent" ring={ring} {...on} />);
    const card = screen.getByTestId('incoming-call');
    expect(card.textContent!.indexOf('The study waits on it.')).toBeLessThan(
      card.textContent!.indexOf('Infra PR 2492 has queued on CI.'),
    );
    for (const [label, fn] of [
      ['Answer', on.answer],
      ['Decline', on.decline],
      ['Later', on.later],
      ['Text me instead', on.textMe],
    ] as const) {
      fireEvent.click(screen.getByRole('button', { name: label }));
      expect(fn).toHaveBeenCalledTimes(1);
    }
    expect(screen.getByText(/nothing is captured until you answer/i)).toBeTruthy();
  });

  it('a call request offers Accept, Later, Decline, and no Text me', () => {
    const on = { answer: vi.fn(), decline: vi.fn(), later: vi.fn(), textMe: vi.fn() };
    render(() => (
      <IncomingCall kind="call_request" ring={{ ...ring, why_now: undefined }} {...on} />
    ));
    expect(screen.getByRole('button', { name: 'Accept' })).toBeTruthy();
    expect(screen.queryByRole('button', { name: 'Answer' })).toBeNull();
    expect(screen.queryByRole('button', { name: 'Text me instead' })).toBeNull();
    fireEvent.click(screen.getByRole('button', { name: 'Accept' }));
    expect(on.answer).toHaveBeenCalledTimes(1);
  });
});

const entries: CallPanelEntry[] = [
  {
    type: 'transcript',
    role: 'assistant',
    turn: 0,
    text: 'This cannot wait. If this can wait, say later.',
  },
  { type: 'transcript', role: 'user', turn: 1, text: 'Which job is it on?' },
  { type: 'transcript', role: 'assistant', turn: 1, text: 'Merge matrices.' },
  { type: 'finding', turn: 1, text: 'Merge matrices finished at 00:10.' },
];

describe('CallPanel', () => {
  it('separates the spoken transcript from the agent findings', () => {
    render(() => (
      <CallPanel
        state="listening"
        talker="cascade"
        entries={entries}
        timings={[]}
        decisions={[]}
        brief="# Call brief"
        onHangup={() => undefined}
      />
    ));
    const transcript = screen.getByTestId('call-transcript');
    const findings = screen.getByTestId('call-findings');
    expect(transcript.textContent).toContain('Which job is it on?');
    expect(transcript.textContent).not.toContain('Merge matrices finished at 00:10.');
    expect(findings.textContent).toContain('Merge matrices finished at 00:10.');
  });

  it("shows the thinking assistant's activity: asked, thinking, nothing to add, a finding", () => {
    render(() => (
      <CallPanel
        state="listening"
        talker="minicpm"
        entries={[]}
        brain={[
          { turn: 1, state: 'nothing', question: 'Hello?', secs: 3.1 },
          {
            turn: 2,
            state: 'finding',
            question: "What's this about?",
            text: 'It pins the talker image.',
            secs: 11.9,
          },
          { turn: 3, state: 'asked', question: 'Okay.' },
        ]}
        timings={[]}
        decisions={[]}
        brief="# Call brief"
        onHangup={() => undefined}
      />
    ));
    const box = screen.getByTestId('call-findings');
    const rows = box.querySelectorAll('[data-testid="call-brain-row"]');
    expect(rows).toHaveLength(3);
    expect(rows[0]!.textContent).toContain('Nothing to add');
    expect(rows[1]!.textContent).toContain('It pins the talker image.');
    expect(rows[1]!.textContent).toContain('11.90 s');
    expect(rows[2]!.textContent).toContain('Thinking');
    expect(rows[2]!.textContent).toContain('Okay.');
    // The box comes before the transcript, where the operator looks first.
    const transcript = screen.getByTestId('call-transcript');
    expect(box.compareDocumentPosition(transcript) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
  });

  it('shows the brief beside the transcript, the talker, and the prototype warning', () => {
    render(() => (
      <CallPanel
        state="assistant-speaking"
        talker="minicpm"
        entries={entries}
        timings={[]}
        decisions={[]}
        brief={'# Call brief: X\n\n## Facts\n\n- Opened 24 November 14:53'}
        onHangup={() => undefined}
      />
    ));
    expect(screen.getByTestId('call-brief').textContent).toContain('Opened 24 November 14:53');
    expect(screen.getByTestId('call-talker').textContent).toMatch(/MiniCPM-o/);
    expect(screen.getByText(/may state details the brief does not back/i)).toBeTruthy();
  });

  it('hides the prototype warning when prototype is false', () => {
    render(() => (
      <CallPanel
        state="listening"
        talker="minicpm"
        entries={entries}
        timings={[]}
        decisions={[]}
        brief="# Call brief"
        prototype={false}
        onHangup={() => undefined}
      />
    ));
    expect(screen.queryByTestId('call-prototype-disclaimer')).toBeNull();
    expect(screen.queryByText(/may state details the brief does not back/i)).toBeNull();
  });

  it('reports per-turn latencies and their median', () => {
    render(() => (
      <CallPanel
        state="listening"
        talker="minicpm"
        entries={entries}
        timings={[
          { turn: 1, what: 'reply', secs: 1.5 },
          { turn: 2, what: 'reply', secs: 2.5 },
          { turn: 3, what: 'reply', secs: 2.0 },
          { turn: 1, what: 'finding', secs: 8.25 },
        ]}
        decisions={[]}
        brief=""
        onHangup={() => undefined}
      />
    ));
    const timings = screen.getByTestId('call-timings');
    expect(timings.textContent).toContain('1.50 s');
    expect(timings.textContent).toContain('8.25 s');
    expect(screen.getByTestId('call-median-reply').textContent).toContain('2.00 s');
  });

  it('while in the call: the microphone is shown on, and Hang up hangs up', () => {
    const onHangup = vi.fn();
    render(() => (
      <CallPanel
        state="user-speaking"
        talker="minicpm"
        entries={[]}
        timings={[]}
        decisions={[]}
        brief=""
        onHangup={onHangup}
      />
    ));
    expect(screen.getByTestId('call-mic').textContent).toMatch(/Microphone on/);
    fireEvent.click(screen.getByRole('button', { name: 'Hang up' }));
    expect(onHangup).toHaveBeenCalledTimes(1);
  });

  it('after the end: the microphone is off, the reason shown, decisions listed, no Hang up', () => {
    render(() => (
      <CallPanel
        state="ended"
        endedReason="user_requested"
        talker="minicpm"
        entries={entries}
        timings={[]}
        decisions={[{ turn: 3, text: 'Wait for infra#2492 to land.' }]}
        brief=""
        onHangup={() => undefined}
      />
    ));
    expect(screen.getByTestId('call-mic').textContent).toMatch(/Microphone off/);
    expect(screen.getByTestId('call-ended').textContent).toMatch(/You ended the call/);
    expect(screen.getByTestId('call-decisions').textContent).toContain(
      'Wait for infra#2492 to land.',
    );
    expect(screen.queryByRole('button', { name: 'Hang up' })).toBeNull();
  });
});
