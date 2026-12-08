/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * VCP-M1c: the ring toast (components/calls/RingToast.tsx; WebUI-PRD.md
 * WCALL-AREQ1–3): what an urgent call and a call request show, no capture
 * before Answer, the focus rule, the shortcuts acting only while a ring
 * shows, the announcement, the tab title and the motion setting, and the
 * notices a ring ends with.
 *
 * Mocks: the calls' stand-in (stand-ins/calls.ts), the same scripted
 * services the stories use. The units under test are what the toast shows
 * and what it asks the services, never the network or a microphone.
 */

import { afterEach, describe, expect, it } from 'vitest';
import { cleanup, fireEvent, render, screen, waitFor } from '@solidjs/testing-library';

import { setMotionSetting } from '@agent-harbor/webui-shared/lib/motion';

import { createRingsVM } from '~/lib/voice/calls/rings';
import {
  STORY_CALL_REQUEST_RING,
  STORY_URGENT_RING,
  type StandInCallsOptions,
  createStandInCalls,
} from '~/stand-ins/calls';
import { RingToast, isTextField, ringShortcut } from '../RingToast';

afterEach(() => {
  cleanup();
  setMotionSetting('system');
  document.title = '';
});

function mount(options: StandInCallsOptions, platform: 'mac' | 'other' = 'mac') {
  const calls = createStandInCalls(options);
  const vm = createRingsVM(calls.services);
  render(() => (
    <RingToast vm={vm} platform={platform} microphoneHelpUrl="https://example.test/mic" />
  ));
  return { calls, vm };
}

const button = (name: RegExp) => screen.getByRole('button', { name });

// The file's first test pays the cold module load; on a loaded host that
// exceeds Vitest's default 5 s, which says nothing about the toast.
describe('RingToast', { timeout: 20_000 }, () => {
  it('an urgent call shows its reason and Why now before the situation, and captures nothing', () => {
    const { calls } = mount({ rings: [STORY_URGENT_RING] });
    const toast = screen.getByRole('alertdialog');
    const text = toast.textContent ?? '';
    expect(text.indexOf('Something irreversible')).toBeLessThan(
      text.indexOf('The fes-m13 session'),
    );
    expect(text.indexOf('Why now')).toBeLessThan(text.indexOf('The fes-m13 session'));
    for (const name of [/^Answer/, /^Decline/, /^Text me instead/])
      expect(button(name)).toBeTruthy();
    expect(screen.getByText('Later')).toBeTruthy();
    expect(screen.getByText(/nothing is captured until you answer/i)).toBeTruthy();
    expect(calls.log).toEqual([]);
  });

  it('a call request shows who asks and its first question, with Accept, Later and Decline', () => {
    mount({ rings: [STORY_CALL_REQUEST_RING] }, 'other');
    expect(screen.getByText(/from the Manager/)).toBeTruthy();
    expect(screen.getByTestId('incoming-first-question').textContent).toContain('Retry once more');
    expect(button(/^Accept/)).toBeTruthy();
    expect(button(/^Decline/)).toBeTruthy();
    expect(screen.queryByRole('button', { name: /Text me instead/ })).toBeNull();
    expect(button(/^Accept/).textContent).toContain('Alt+Shift+A');
  });

  it('is an alertdialog labelled by its title, and announced once', async () => {
    mount({ rings: [STORY_URGENT_RING] });
    const toast = screen.getByRole('alertdialog');
    const title = document.getElementById(toast.getAttribute('aria-labelledby')!);
    expect(title?.textContent).toBe(STORY_URGENT_RING.title);
    expect(document.getElementById(toast.getAttribute('aria-describedby')!)).toBeTruthy();
    await waitFor(() =>
      expect(screen.getByTestId('call-ring-announcement').textContent).toBe(
        `Urgent call: ${STORY_URGENT_RING.title}`,
      ),
    );
  });

  it('takes the focus to Answer, but never from a text field', async () => {
    const input = document.createElement('input');
    document.body.append(input);
    input.focus();
    mount({ rings: [STORY_URGENT_RING] });
    await Promise.resolve();
    await Promise.resolve();
    expect(document.activeElement).toBe(input);
    input.remove();
    cleanup();
    mount({ rings: [STORY_URGENT_RING] });
    await waitFor(() => expect(document.activeElement?.textContent).toMatch(/^Answer/));
  });

  it('wcall_areq10_a_key_pressed_as_the_ring_takes_the_focus_does_not_answer', async () => {
    let t = 0;
    const calls = createStandInCalls({ rings: [STORY_URGENT_RING] });
    const vm = createRingsVM(calls.services);
    t = 1000;
    render(() => <RingToast vm={vm} platform="mac" now={() => t} />);
    await waitFor(() => expect(document.activeElement?.textContent).toMatch(/^Answer/));
    const answer = document.activeElement as HTMLElement;
    // Enter pressed 200 ms after the ring took the focus: no answer.
    t = 1200;
    fireEvent.keyDown(answer, { key: 'Enter', code: 'Enter' });
    fireEvent.click(answer);
    await Promise.resolve();
    expect(calls.log).toEqual([]);
    fireEvent.keyUp(answer, { key: 'Enter', code: 'Enter' });
    // A press that began well after the move answers.
    t = 2000;
    fireEvent.keyDown(answer, { key: 'Enter', code: 'Enter' });
    fireEvent.click(answer);
    await waitFor(() =>
      expect(calls.log).toEqual(['microphone', `respond ${STORY_URGENT_RING.ringId} answer`]),
    );
  });

  it('the shortcuts answer and decline while a ring shows, and leave the keys alone otherwise', async () => {
    const { calls } = mount({ rings: [STORY_URGENT_RING] });
    const answer = new KeyboardEvent('keydown', {
      code: 'KeyA',
      altKey: true,
      shiftKey: true,
      cancelable: true,
    });
    window.dispatchEvent(answer);
    expect(answer.defaultPrevented).toBe(true);
    await waitFor(() =>
      expect(calls.log).toEqual(['microphone', `respond ${STORY_URGENT_RING.ringId} answer`]),
    );
    // Nothing rings now: the same chord reaches the page.
    const typed = new KeyboardEvent('keydown', {
      code: 'KeyA',
      altKey: true,
      shiftKey: true,
      cancelable: true,
    });
    window.dispatchEvent(typed);
    expect(typed.defaultPrevented).toBe(false);
  });

  it('a denied microphone keeps the ring, with Later and Text me, and links to help', async () => {
    const { calls } = mount({ rings: [STORY_URGENT_RING], microphone: 'denied' });
    fireEvent.click(button(/^Answer/));
    await waitFor(() =>
      expect(screen.getByTestId('incoming-notice').textContent).toMatch(/microphone is blocked/),
    );
    expect(calls.log).toEqual(['microphone']);
    expect(screen.queryByRole('button', { name: /^Answer/ })).toBeNull();
    expect(button(/Text me instead/)).toBeTruthy();
    expect(screen.getByRole('link', { name: /allow the microphone/ }).getAttribute('href')).toBe(
      'https://example.test/mic',
    );
  });

  it('answered elsewhere and missed rings say so, with nothing to press', () => {
    mount({
      rings: [STORY_URGENT_RING, STORY_CALL_REQUEST_RING],
      then: [
        {
          event: 'ring_ended',
          ringId: STORY_URGENT_RING.ringId,
          outcome: 'answered',
          by: { id: 'phone', label: 'Phone' },
        },
        { event: 'ring_ended', ringId: STORY_CALL_REQUEST_RING.ringId, outcome: 'unanswered' },
      ],
    });
    const notices = screen.getAllByTestId('incoming-notice').map(notice => notice.textContent);
    expect(notices).toEqual(['Answered on Phone.', 'Missed call. It is in your inbox.']);
    expect(screen.queryAllByRole('button')).toHaveLength(0);
  });

  it('cannot answer on an address that is not a secure context', () => {
    mount({ rings: [STORY_URGENT_RING], secureContext: false });
    expect((button(/^Answer/) as HTMLButtonElement).disabled).toBe(true);
    expect(screen.getByTestId('incoming-answer-disabled').textContent).toMatch(/HTTPS/);
  });

  it('the tab title reads "Call: <title>" while it rings, steadily with motion off', () => {
    setMotionSetting('off');
    document.title = 'Agent Harbor';
    mount({ rings: [STORY_URGENT_RING] });
    expect(document.title).toBe(`Call: ${STORY_URGENT_RING.title}`);
    cleanup();
    expect(document.title).toBe('Agent Harbor');
  });
});

describe('ringShortcut and isTextField', () => {
  it('match Alt+Shift with the key code only', () => {
    const base = { altKey: true, shiftKey: true, ctrlKey: false, metaKey: false };
    expect(ringShortcut({ ...base, code: 'KeyA' })).toBe('answer');
    expect(ringShortcut({ ...base, code: 'KeyD' })).toBe('decline');
    expect(ringShortcut({ ...base, code: 'KeyB' })).toBeUndefined();
    expect(ringShortcut({ ...base, metaKey: true, code: 'KeyA' })).toBeUndefined();
    expect(ringShortcut({ ...base, shiftKey: false, code: 'KeyA' })).toBeUndefined();
  });

  it('a text field is one that takes typing', () => {
    const text = document.createElement('input');
    const checkbox = Object.assign(document.createElement('input'), { type: 'checkbox' });
    expect(isTextField(text)).toBe(true);
    expect(isTextField(checkbox)).toBe(false);
    expect(isTextField(document.createElement('textarea'))).toBe(true);
    expect(isTextField(document.createElement('button'))).toBe(false);
    expect(isTextField(null)).toBe(false);
  });
});
