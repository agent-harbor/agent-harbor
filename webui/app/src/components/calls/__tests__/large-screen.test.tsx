/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Large-screen mode's call, verdict card and ring banner (specs/WebUI-PRD.md
 * WCALL-AREQ9, and WCALL-AREQ10's start focus): what each shows and in what
 * order, Confirm focused first, "Done" with Undo for 10 s before anything is
 * sent, the countdown as text with motion off, Change and Back out of it, a
 * ring banner in the call's flow that never takes the focus, the subtree's
 * large-screen marker (the 6 px focus ring) and its theme substitution.
 *
 * Mocks: the call's stand-in (stand-ins/calls.ts), the scripted stream the
 * stories use, since the units under test are the components. Vitest's fake
 * timers stand for the 10 s of Undo.
 */

import { afterEach, describe, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen } from '@solidjs/testing-library';

import { createCallVM, type CallVerdict } from '~/lib/voice/calls/call';
import { STORY_ANSWERED_AT, createStandInCall } from '~/stand-ins/calls';
import { LargeRingBanner } from '../large-screen/LargeRingBanner';
import { LargeScreenCall } from '../large-screen/LargeScreenCall';
import { LargeVerdictCard } from '../large-screen/LargeVerdictCard';
import { largeScreenTheme } from '~/lib/voice/calls/large-screen-theme';

afterEach(() => {
  cleanup();
  vi.useRealTimers();
});

const TEXT = `# Verdict
## Question
Retry, or hold the branch?
## Decision
Hold the branch until the test is fixed.
## Reasoning
It failed twice.
## Conditions and follow-ups
The session files an issue; the Manager tells the owner.
## Still open
Who owns the test.
## Confidence
Low: turns 2 and 4.
`;

const toConfirm = (extra: Partial<CallVerdict> = {}): CallVerdict => ({
  n: 1,
  state: 'to_confirm',
  text: TEXT,
  confidence: 'low',
  confidenceTurns: [2, 4],
  ...extra,
});

function card(verdict: CallVerdict, motion = true) {
  const onAnswer = vi.fn();
  render(() => <LargeVerdictCard verdict={verdict} onAnswer={onAnswer} motion={motion} />);
  return onAnswer;
}

describe('LargeVerdictCard (WCALL-AREQ9)', { timeout: 20_000 }, () => {
  it('shows a low confidence, then the decision, the conditions and the open items', () => {
    card(toConfirm());
    const order = [
      'large-verdict-confidence',
      'large-verdict-decision',
      'large-verdict-conditions',
      'large-verdict-open',
    ].map(id => screen.getByTestId(id));
    for (let i = 1; i < order.length; i++) {
      expect(
        order[i - 1]!.compareDocumentPosition(order[i]!) & Node.DOCUMENT_POSITION_FOLLOWING,
      ).toBeTruthy();
    }
    expect(screen.getByTestId('large-verdict-confidence').textContent).toContain('turns 2, 4');
    expect(screen.getByTestId('large-verdict-decision').textContent).toBe(
      'Hold the branch until the test is fixed.',
    );
    expect(screen.queryByText('It failed twice.')).toBeNull();
    expect(screen.getByTestId('large-verdict-actions').querySelectorAll('button')).toHaveLength(3);
  });

  it('the focus starts on Confirm (WCALL-AREQ10)', () => {
    card(toConfirm());
    expect(document.activeElement).toBe(screen.getByTestId('large-verdict-confirm'));
  });

  it('a confirm shows Done with Undo for 10 s, and is sent only then', () => {
    vi.useFakeTimers();
    const onAnswer = card(toConfirm());
    fireEvent.click(screen.getByTestId('large-verdict-confirm'));
    expect(screen.getByTestId('large-verdict-done').textContent).toContain('Done');
    vi.advanceTimersByTime(9_000);
    expect(onAnswer).not.toHaveBeenCalled();
    vi.advanceTimersByTime(1_000);
    expect(onAnswer).toHaveBeenCalledWith('confirm', undefined);
  });

  it('Undo within the 10 s sends nothing and goes back to the review', () => {
    vi.useFakeTimers();
    const onAnswer = card(toConfirm());
    fireEvent.click(screen.getByTestId('large-verdict-discard'));
    vi.advanceTimersByTime(4_000);
    fireEvent.click(screen.getByTestId('large-verdict-undo'));
    vi.advanceTimersByTime(20_000);
    expect(onAnswer).not.toHaveBeenCalled();
    expect(screen.getByTestId('large-verdict-actions')).toBeTruthy();
  });

  it('with motion off the countdown is text; with it on, a bar', () => {
    vi.useFakeTimers();
    card(toConfirm(), false);
    fireEvent.click(screen.getByTestId('large-verdict-confirm'));
    expect(screen.getByTestId('large-verdict-countdown-text').textContent).toBe(
      '10 s left to undo',
    );
    vi.advanceTimersByTime(1_000);
    expect(screen.getByTestId('large-verdict-countdown-text').textContent).toBe('9 s left to undo');
    expect(screen.queryByTestId('large-verdict-countdown-bar')).toBeNull();
    cleanup();
    card(toConfirm(), true);
    fireEvent.click(screen.getByTestId('large-verdict-confirm'));
    expect(screen.getByTestId('large-verdict-countdown-bar')).toBeTruthy();
  });

  it('Change opens the text, and Confirm confirms the changed text', () => {
    vi.useFakeTimers();
    const onAnswer = card(toConfirm());
    fireEvent.click(screen.getByTestId('large-verdict-change'));
    const editor = screen.getByTestId('large-verdict-editor') as HTMLTextAreaElement;
    expect(editor.value).toBe(TEXT);
    fireEvent.input(editor, { target: { value: 'Hold it until Monday.' } });
    fireEvent.click(screen.getByTestId('large-verdict-confirm'));
    vi.advanceTimersByTime(10_000);
    expect(onAnswer).toHaveBeenCalledWith('confirm', 'Hold it until Monday.');
  });

  it("Back (Escape, or a remote's Back) closes the editor and sends nothing (WCALL-AREQ10)", async () => {
    for (const key of ['Escape', 'GoBack']) {
      vi.useFakeTimers();
      const onAnswer = card(toConfirm());
      fireEvent.click(screen.getByTestId('large-verdict-change'));
      fireEvent.keyDown(screen.getByTestId('large-verdict-editor'), { key });
      expect(screen.queryByTestId('large-verdict-editor')).toBeNull();
      await Promise.resolve(); // the focus moves back to Confirm in a microtask
      expect(document.activeElement).toBe(screen.getByTestId('large-verdict-confirm'));
      vi.advanceTimersByTime(20_000);
      expect(onAnswer).not.toHaveBeenCalled();
      cleanup();
      vi.useRealTimers();
    }
  });

  it('the primary action carries an icon as well as its edge, never a fill', () => {
    card(toConfirm());
    const confirm = screen.getByTestId('large-verdict-confirm');
    expect(confirm.textContent).toBe('✓ Confirm');
    expect(confirm.className).toContain('border-brand');
  });

  it('a delegated decision shows as recorded, with nothing to press', () => {
    card(toConfirm({ state: 'delegated', confidence: 'high' }));
    expect(screen.getByTestId('large-verdict-status').textContent).toContain('Recorded as decided');
    expect(screen.queryByTestId('large-verdict-confirm')).toBeNull();
    expect(screen.queryByTestId('large-verdict-confidence')).toBeNull();
  });
});

describe('LargeScreenCall (WCALL-AREQ9)', { timeout: 20_000 }, () => {
  function mount(
    view: { audioOn?: string; item?: { n: number; total: number; title: string } } = {},
  ) {
    const call = createStandInCall();
    const vm = createCallVM(call.services, {
      callId: 'call-1',
      title: 'The fes-m13 landing failed twice',
      answeredAt: STORY_ANSWERED_AT,
    });
    render(() => <LargeScreenCall vm={vm} microphone="live" {...view} />);
    return { call, vm };
  }

  it('marks its subtree as large-screen mode, so the focus ring is 6 px (WCALL-AREQ10)', () => {
    mount();
    expect(screen.getByTestId('large-call').getAttribute('data-display')).toBe('large');
  });

  it("a ring is a banner in the call's flow, above its header", () => {
    const call = createStandInCall();
    const vm = createCallVM(call.services, {
      callId: 'call-1',
      title: 'The fes-m13 landing failed twice',
      answeredAt: STORY_ANSWERED_AT,
    });
    render(() => (
      <LargeScreenCall
        vm={vm}
        microphone="live"
        ring={
          <LargeRingBanner
            kind="urgent"
            title="A force-push to dev"
            answer={() => {}}
            decline={() => {}}
          />
        }
      />
    ));
    const banner = screen.getByTestId('large-ring-banner');
    const header = screen.getByTestId('large-call-state');
    expect(screen.getByTestId('large-call').contains(banner)).toBe(true);
    expect(banner.compareDocumentPosition(header) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
  });

  it('a theme under 7:1 shows its substitute in this subtree; any other keeps its own', () => {
    const call = createStandInCall();
    const vm = createCallVM(call.services, {
      callId: 'c',
      title: 'T',
      answeredAt: STORY_ANSWERED_AT,
    });
    render(() => (
      <LargeScreenCall vm={vm} microphone="live" theme="dusk" substitutes={{ dusk: 'dark' }} />
    ));
    expect(screen.getByTestId('large-call').getAttribute('data-theme')).toBe('dark');
    cleanup();
    render(() => (
      <LargeScreenCall vm={vm} microphone="live" theme="fjord" substitutes={{ dusk: 'dark' }} />
    ));
    expect(screen.getByTestId('large-call').hasAttribute('data-theme')).toBe(false);
  });

  it('shows the state, the microphone and the last two spoken turns, not the assistant', () => {
    const { vm } = mount();
    const turns = screen.getAllByTestId('large-call-turn');
    expect(turns).toHaveLength(Math.min(2, vm.transcript().length));
    expect(turns.at(-1)?.textContent).toContain(vm.transcript().at(-1)!.text);
    expect(screen.getByTestId('large-call-state').textContent).toBeTruthy();
    expect(screen.getByTestId('large-call').textContent).not.toContain(
      'upload_dialog.spec.ts timed out',
    );
  });

  it('shows the item of an inbox voice mode call, and the audio surface as a companion display', () => {
    mount({ audioOn: 'Phone', item: { n: 2, total: 5, title: 'The release branch' } });
    expect(screen.getByTestId('large-call-item').textContent).toBe(
      'Item 2 of 5: The release branch',
    );
    expect(screen.getByTestId('large-call-microphone').textContent).toBe(
      'Microphone on · Audio on Phone',
    );
  });
});

describe('LargeRingBanner (WCALL-AREQ9)', () => {
  it('shows the ring and never takes the focus', () => {
    const before = document.createElement('button');
    document.body.append(before);
    before.focus();
    const answer = vi.fn();
    render(() => (
      <LargeRingBanner
        kind="urgent"
        title="A force-push to dev"
        whyNow="In ten minutes."
        answer={answer}
        decline={() => {}}
      />
    ));
    expect(screen.getByTestId('large-ring-banner').textContent).toContain(
      'Urgent call: A force-push to dev',
    );
    expect(document.activeElement).toBe(before);
    fireEvent.click(screen.getByTestId('large-ring-answer'));
    expect(answer).toHaveBeenCalledTimes(1);
    before.remove();
  });
});

describe('largeScreenTheme (WCALL-AREQ9)', () => {
  it("names a listed theme's substitute, and nothing for any other theme", () => {
    expect(largeScreenTheme('dusk', { dusk: 'dark' })).toBe('dark');
    expect(largeScreenTheme('fjord', { dusk: 'dark' })).toBeUndefined();
    expect(largeScreenTheme(undefined, { dusk: 'dark' })).toBeUndefined();
    expect(largeScreenTheme('no-such-theme', { dusk: 'dark' })).toBeUndefined();
  });
});
