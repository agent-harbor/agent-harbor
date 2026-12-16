/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The call panel and the call bar (specs/WebUI-PRD.md WCALL-AREQ4) over a
 * scripted call: the state and the time, the microphone always shown, the
 * transcript apart from the assistant's rows, the decisions, the timings only
 * when turned on, Hang up, and Show on… (WCALL-AREQ9).
 *
 * Mocks: the call's services are the stand-in (stand-ins/calls.ts), a
 * scripted event stream, because the units under test are the components;
 * the stream itself is call.test.ts's and the hub's.
 */

import { createSignal } from 'solid-js';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen, waitFor } from '@solidjs/testing-library';

import { createCallVM } from '~/lib/voice/calls/call';
import { createCallActivation } from '~/lib/voice/calls/activation';
import { STORY_ANSWERED_AT, createStandInCall, type StandInCallOptions } from '~/stand-ins/calls';
import { CallBar, CallPanel, type CallMicrophoneState, type CallShowOn } from '../CallPanel';

afterEach(cleanup);

function mount(
  options: StandInCallOptions = {},
  view: {
    microphone?: CallMicrophoneState;
    showTimings?: boolean;
    onCollapse?: () => void;
    showOn?: CallShowOn;
  } = {},
) {
  const call = createStandInCall(options);
  const vm = createCallVM(call.services, {
    callId: 'call-1',
    title: 'The fes-m13 landing failed twice',
    answeredAt: STORY_ANSWERED_AT,
  });
  render(() => (
    <CallPanel
      vm={vm}
      brief="Plain words first."
      facts={['fes-m13']}
      microphone={view.microphone}
      showTimings={view.showTimings}
      onCollapse={view.onCollapse}
      showOn={view.showOn}
    />
  ));
  return { call, vm };
}

// The file's first test pays the cold module load; on a loaded host that
// exceeds Vitest's default 5 s, which says nothing about the panel.
describe('CallPanel', { timeout: 20_000 }, () => {
  it('vcp_1d_shows_the_state_the_time_and_the_microphone', () => {
    const { call } = mount();
    expect(screen.getByTestId('call-state').textContent).toBe('Listening · 4:07');
    expect(screen.getByTestId('call-microphone').textContent).toBe('Microphone on');
    call.emit({ event: 'state', state: 'user_speaking' });
    call.advance(1);
    expect(screen.getByTestId('call-state').textContent).toBe("You're speaking · 4:08");
  });

  it('vcp_1d_the_microphone_state_is_shown_even_when_muted', () => {
    mount({}, { microphone: 'muted' });
    expect(screen.getByTestId('call-microphone').textContent).toBe('Microphone muted');
  });

  it('vcp_1d_the_transcript_and_the_assistant_are_apart', () => {
    mount();
    const transcript = screen.getByTestId('call-transcript');
    const assistant = screen.getByTestId('call-assistant');
    expect(transcript.textContent).not.toContain('upload_dialog.spec.ts timed out');
    expect(assistant.textContent).toContain('upload_dialog.spec.ts timed out');
    expect(assistant.textContent).toContain('Found (6.8 s)');
    expect(screen.getAllByTestId('call-transcript-line')[1]?.dataset['role']).toBe('user');
  });

  it('shows the brief with its facts, and the decision once (not again as its read-back)', () => {
    mount();
    expect(screen.getByTestId('call-brief').textContent).toContain('Plain words first.');
    expect(screen.getByTestId('call-facts').textContent).toContain('fes-m13');
    expect(screen.getAllByTestId('call-decision')).toHaveLength(1);
    expect(screen.queryByTestId('call-readback')).toBeNull();
  });

  it('a read-back not yet confirmed shows as a read-back', () => {
    const { call } = mount({ events: [] });
    call.emit({ event: 'readback', turn: 4, text: 'Merge on Friday.' });
    expect(screen.getByTestId('call-readback').textContent).toContain('Merge on Friday.');
  });

  it('vcp_1d_timings_only_when_turned_on', () => {
    mount();
    expect(screen.queryByTestId('call-timings')).toBeNull();
    cleanup();
    mount({}, { showTimings: true });
    expect(screen.getByTestId('call-timings').textContent).toContain(
      'first audio: 0.42 s (prepared)',
    );
  });

  it('Hang up ends the call and says so; a second press does nothing', async () => {
    const { call } = mount();
    fireEvent.click(screen.getByTestId('call-hang-up'));
    await waitFor(() => expect(screen.getByTestId('call-ended').textContent).toBe('You hung up.'));
    expect((screen.getByTestId('call-hang-up') as HTMLButtonElement).disabled).toBe(true);
    expect(call.log.filter(entry => entry.startsWith('hangup'))).toHaveLength(1);
  });

  it('a failed hang-up is shown, and the call goes on', async () => {
    mount({ hangUpFails: true });
    fireEvent.click(screen.getByTestId('call-hang-up'));
    await waitFor(() => expect(screen.getByTestId('call-hang-up-error')).toBeTruthy());
    expect(screen.queryByTestId('call-ended')).toBeNull();
  });

  it('Collapse is offered only with a place to collapse to', () => {
    const onCollapse = vi.fn();
    mount({}, { onCollapse });
    fireEvent.click(screen.getByTestId('call-collapse'));
    expect(onCollapse).toHaveBeenCalledTimes(1);
    cleanup();
    mount();
    expect(screen.queryByTestId('call-collapse')).toBeNull();
  });
});

describe('CallPanel, Show on… (WCALL-AREQ9)', { timeout: 20_000 }, () => {
  const tv = { id: 'tv-1', label: 'Living room TV' };
  const desk = { id: 'desk', label: 'Desk' };
  const showOn = (targets: () => Promise<{ id: string; label: string }[]>) => ({
    targets: vi.fn(targets),
    show: vi.fn(async (_surfaceId: string) => undefined),
  });

  it('wcall_areq9_show_on_lists_the_screens_when_opened_and_sends_the_call', async () => {
    const services = showOn(async () => [tv, desk]);
    mount({}, { showOn: services });
    expect(services.targets).not.toHaveBeenCalled();
    fireEvent.click(screen.getByTestId('call-show-on'));
    await waitFor(() =>
      expect(screen.getAllByTestId('call-show-on-target').map(b => b.textContent)).toEqual([
        'Living room TV',
        'Desk',
      ]),
    );
    fireEvent.click(screen.getAllByTestId('call-show-on-target')[0]!);
    expect(services.show).toHaveBeenCalledWith('tv-1');
    await waitFor(() =>
      expect(screen.getByTestId('call-show-on-status').textContent).toBe(
        'Showing on Living room TV',
      ),
    );
    expect(screen.queryByTestId('call-show-on-list')).toBeNull();
  });

  it('wcall_areq9_show_on_says_when_no_other_screen_is_open', async () => {
    mount({}, { showOn: showOn(async () => []) });
    fireEvent.click(screen.getByTestId('call-show-on'));
    await waitFor(() =>
      expect(screen.getByTestId('call-show-on-empty').textContent).toBe('No other screen is open'),
    );
    expect(screen.queryAllByTestId('call-show-on-target')).toHaveLength(0);
  });

  it('wcall_areq9_show_on_reads_the_list_again_each_time_it_opens', async () => {
    let open = [tv];
    const services = showOn(async () => open);
    mount({}, { showOn: services });
    fireEvent.click(screen.getByTestId('call-show-on'));
    await waitFor(() => expect(screen.getAllByTestId('call-show-on-target')).toHaveLength(1));
    fireEvent.click(screen.getByTestId('call-show-on'));
    expect(screen.queryByTestId('call-show-on-list')).toBeNull();
    open = [tv, desk];
    fireEvent.click(screen.getByTestId('call-show-on'));
    await waitFor(() => expect(screen.getAllByTestId('call-show-on-target')).toHaveLength(2));
    expect(services.targets).toHaveBeenCalledTimes(2);
  });

  it('a refused Show on… is said, and a list that cannot be read too', async () => {
    const services = showOn(async () => [tv]);
    services.show.mockRejectedValueOnce(new Error('that surface has no screen'));
    mount({}, { showOn: services });
    fireEvent.click(screen.getByTestId('call-show-on'));
    await waitFor(() => expect(screen.getAllByTestId('call-show-on-target')).toHaveLength(1));
    fireEvent.click(screen.getAllByTestId('call-show-on-target')[0]!);
    await waitFor(() =>
      expect(screen.getByTestId('call-show-on-status').textContent).toBe(
        'Could not show it on Living room TV: that surface has no screen',
      ),
    );
    services.targets.mockRejectedValueOnce(new Error('offline'));
    fireEvent.click(screen.getByTestId('call-show-on'));
    await waitFor(() =>
      expect(screen.getByTestId('call-show-on-error').textContent).toBe(
        'Could not list your screens: offline',
      ),
    );
  });

  it('wcall_areq10_back_closes_the_show_on_list_without_collapsing_the_panel', async () => {
    const onCollapse = vi.fn();
    mount({}, { showOn: showOn(async () => [tv]), onCollapse });
    fireEvent.click(screen.getByTestId('call-show-on'));
    await waitFor(() => expect(screen.getAllByTestId('call-show-on-target')).toHaveLength(1));
    const target = screen.getAllByTestId('call-show-on-target')[0]!;
    target.focus();
    fireEvent.keyDown(target, { key: 'Escape' });
    expect(screen.queryByTestId('call-show-on-list')).toBeNull();
    expect(onCollapse).not.toHaveBeenCalled();
    expect(document.activeElement).toBe(screen.getByTestId('call-show-on'));
  });

  it('offers no Show on… without its service', () => {
    mount();
    expect(screen.queryByTestId('call-show-on')).toBeNull();
  });
});

describe('CallBar', { timeout: 20_000 }, () => {
  it('vcp_1d_the_bar_shows_title_state_microphone_time_and_reopens_the_panel', () => {
    const call = createStandInCall();
    const vm = createCallVM(call.services, {
      callId: 'call-1',
      title: 'The fes-m13 landing failed twice',
      answeredAt: STORY_ANSWERED_AT,
    });
    const onOpen = vi.fn();
    render(() => <CallBar vm={vm} onOpen={onOpen} />);
    const bar = screen.getByTestId('call-bar');
    expect(bar.textContent).toContain('The fes-m13 landing failed twice');
    expect(screen.getByTestId('call-bar-state').textContent).toBe('Listening');
    expect(screen.getByTestId('call-microphone').textContent).toBe('Microphone on');
    expect(screen.getByTestId('call-bar-elapsed').textContent).toBe('4:07');
    fireEvent.click(screen.getByTestId('call-bar-open'));
    expect(onOpen).toHaveBeenCalledTimes(1);
  });

  function mountBar(microphone: CallMicrophoneState = 'live') {
    const call = createStandInCall();
    const vm = createCallVM(call.services, {
      callId: 'call-1',
      title: 'The fes-m13 landing failed twice',
      answeredAt: STORY_ANSWERED_AT,
    });
    const onToggleMute = vi.fn();
    const [mic, setMic] = createSignal<CallMicrophoneState>(microphone);
    render(() => (
      <CallBar vm={vm} microphone={mic()} onOpen={() => {}} onToggleMute={onToggleMute} />
    ));
    return { call, onToggleMute, setMic };
  }

  it('wcall_areq4_the_bar_says_while_its_call_is_live', async () => {
    const { call } = mountBar();
    // The phone's band keeps a live call's bar above the keyboard (WUI-PHONE-AREQ1).
    expect(screen.getByTestId('call-bar').hasAttribute('data-call-live')).toBe(true);
    call.emit({ event: 'ended', reason: 'user_requested' });
    await waitFor(() =>
      expect(screen.getByTestId('call-bar').hasAttribute('data-call-live')).toBe(false),
    );
  });

  it('wcall_areq4_the_compact_bar_makes_the_microphone_state_a_mute_toggle', () => {
    const { onToggleMute, setMic } = mountBar();
    const toggle = screen.getByTestId('call-bar-mute');
    expect(toggle.textContent).toBe('Mic on');
    expect(toggle.getAttribute('aria-pressed')).toBe('false');
    expect(toggle.getAttribute('aria-label')).toBe('Mute the microphone');
    fireEvent.click(toggle);
    expect(onToggleMute).toHaveBeenCalledTimes(1);
    setMic('muted');
    expect(toggle.textContent).toBe('Muted');
    expect(toggle.getAttribute('aria-pressed')).toBe('true');
  });

  it('wcall_areq4_the_compact_form_is_state_microphone_open_and_hang_up_last', () => {
    mountBar();
    const bar = screen.getByTestId('call-bar');
    // The full bar's parts and the compact bar's are marked for the band's
    // keyboard placement to choose; the compact one keeps this order, Hang up
    // last and apart from the toggle.
    const compact = [...bar.children]
      .filter(el => !el.hasAttribute('data-call-bar-full'))
      .map(el => el.getAttribute('data-testid'));
    expect(compact).toEqual(['call-bar-state', 'call-bar-mute', 'call-bar-open', 'call-hang-up']);
    const full = [...bar.querySelectorAll('[data-call-bar-full]')].map(el => el.textContent);
    expect(full).toEqual(['The fes-m13 landing failed twice', 'Microphone on', '4:07']);
    // Outside the keyboard placement the toggle isn't drawn: the full bar keeps
    // the approved indicator.
    expect(screen.getByTestId('call-bar-mute').hasAttribute('data-call-bar-compact')).toBe(true);
  });

  it('wcall_areq4_without_media_the_bar_has_no_mute_toggle', () => {
    const call = createStandInCall();
    const vm = createCallVM(call.services, { callId: 'call-1', title: 'A call' });
    render(() => <CallBar vm={vm} microphone="unavailable" onOpen={() => {}} />);
    expect(screen.queryByTestId('call-bar-mute')).toBeNull();
  });
});

describe('CallPanel, the activation mode (WCALL-AREQ4)', { timeout: 20_000 }, () => {
  function mountWithActivation() {
    const call = createStandInCall();
    const vm = createCallVM(call.services, {
      callId: 'call-1',
      title: 'A call',
      answeredAt: STORY_ANSWERED_AT,
    });
    const muted: boolean[] = [];
    const activation = createCallActivation(
      { mute: () => muted.push(true), unmute: () => muted.push(false) },
      undefined,
    );
    render(() => <CallPanel vm={vm} activation={activation} />);
    return { muted, activation };
  }

  it('offers the three modes, an open microphone first, with no Talk control', () => {
    mountWithActivation();
    const select = screen.getByTestId('call-activation-mode') as HTMLSelectElement;
    expect([...select.options].map(o => o.textContent)).toEqual([
      'Open microphone',
      'Click to talk',
      'Hold to talk',
    ]);
    expect(select.value).toBe('open');
    expect(screen.queryByTestId('call-talk')).toBeNull();
  });

  it('click to talk: the Talk control starts and stops the speech', () => {
    const { muted } = mountWithActivation();
    const select = screen.getByTestId('call-activation-mode') as HTMLSelectElement;
    fireEvent.change(select, { target: { value: 'click' } });
    const talk = screen.getByTestId('call-talk');
    expect(talk.getAttribute('aria-pressed')).toBe('false');
    expect(muted.at(-1)).toBe(true);
    fireEvent.click(talk);
    expect(talk.getAttribute('aria-pressed')).toBe('true');
    expect(muted.at(-1)).toBe(false);
  });

  it('hold to talk: by the pointer, or the space key on the focused control', () => {
    const { muted } = mountWithActivation();
    fireEvent.change(screen.getByTestId('call-activation-mode'), { target: { value: 'hold' } });
    const talk = screen.getByTestId('call-talk');
    fireEvent.pointerDown(talk);
    expect(muted.at(-1)).toBe(false);
    fireEvent.pointerUp(talk);
    expect(muted.at(-1)).toBe(true);
    fireEvent.keyDown(talk, { key: ' ' });
    expect(muted.at(-1)).toBe(false);
    fireEvent.keyUp(talk, { key: ' ' });
    expect(muted.at(-1)).toBe(true);
  });
});

describe('CallPanel, the verdict review (WCALL-AREQ5)', { timeout: 20_000 }, () => {
  const ENDED = [{ event: 'ended', reason: 'user_requested' }] as const;
  const toConfirm = (extra: Record<string, unknown> = {}) =>
    ({ event: 'verdict', n: 1, state: 'to_confirm', text: 'Hold the branch.', ...extra }) as const;

  it('vcp_1e_after_the_call_it_writes_the_verdict_then_offers_it', () => {
    const { call } = mount({ events: [...ENDED] });
    expect(screen.getByTestId('call-verdict-writing').textContent).toBe('Writing the verdict…');
    call.emit(toConfirm());
    expect(screen.queryByTestId('call-verdict-writing')).toBeNull();
    expect(screen.getByTestId('call-verdict-text').textContent?.trim()).toBe('Hold the branch.');
    expect(screen.getByTestId('call-verdict-confirm')).toBeTruthy();
    expect(screen.getByTestId('call-verdict-edit')).toBeTruthy();
    expect(screen.getByTestId('call-verdict-discard')).toBeTruthy();
  });

  it('shows no verdict while the call lasts', () => {
    mount({ events: [] });
    expect(screen.queryByTestId('call-verdicts')).toBeNull();
  });

  it('vcp_1e_confirm_hands_it_over_once', async () => {
    const { call } = mount({ events: [...ENDED, toConfirm()] });
    fireEvent.click(screen.getByTestId('call-verdict-confirm'));
    await waitFor(() =>
      expect(screen.getByTestId('call-verdict-state').textContent).toBe('Confirmed'),
    );
    expect(call.log.filter(line => line.startsWith('verdict'))).toEqual([
      'verdict call-1 1 confirm',
    ]);
    expect(screen.queryByTestId('call-verdict-confirm')).toBeNull();
  });

  it('vcp_1e_edit_confirms_the_edited_text', async () => {
    const { call } = mount({ events: [...ENDED, toConfirm()] });
    fireEvent.click(screen.getByTestId('call-verdict-edit'));
    const editor = screen.getByTestId('call-verdict-editor') as HTMLTextAreaElement;
    expect(editor.value).toBe('Hold the branch.');
    fireEvent.input(editor, { target: { value: 'Hold the branch until Monday.' } });
    fireEvent.click(screen.getByTestId('call-verdict-confirm'));
    await waitFor(() =>
      expect(screen.getByTestId('call-verdict-text').textContent?.trim()).toBe(
        'Hold the branch until Monday.',
      ),
    );
    expect(call.log).toContain('verdict call-1 1 confirm edited');
  });

  it('vcp_1e_discard_keeps_the_record_and_relays_nothing', async () => {
    const { call } = mount({ events: [...ENDED, toConfirm()] });
    fireEvent.click(screen.getByTestId('call-verdict-discard'));
    await waitFor(() =>
      expect(screen.getByTestId('call-verdict-state').textContent).toBe(
        'Discarded: nothing was relayed',
      ),
    );
    expect(screen.getByTestId('call-verdict-text').textContent?.trim()).toBe('Hold the branch.');
    expect(call.log).toContain('verdict call-1 1 discard');
  });

  it('vcp_1e_a_delegated_decision_shows_as_recorded_without_confirm', () => {
    mount({ events: [...ENDED, toConfirm({ state: 'delegated' })] });
    expect(screen.getByTestId('call-verdict-state').textContent).toBe('Recorded as decided');
    expect(screen.queryByTestId('call-verdict-confirm')).toBeNull();
  });

  it('a verdict the engine could not write says so, with nothing to confirm', () => {
    mount({
      events: [...ENDED, { event: 'verdict', n: 1, state: 'failed', error: 'the brain timed out' }],
    });
    expect(screen.getByTestId('call-verdict-failed').textContent).toBe(
      'The verdict could not be written: the brain timed out',
    );
    expect(screen.queryByTestId('call-verdict-confirm')).toBeNull();
  });

  it('wcall_areq5_the_confidence_shows_the_turns_it_cites', () => {
    const { call } = mount({ events: [...ENDED] });
    call.emit(toConfirm({ confidence: 'low', confidenceTurns: [2, 4] }));
    const shown = screen.getByTestId('call-verdict-confidence').textContent ?? '';
    expect(shown).toContain('Low confidence');
    expect(shown).toContain('turns 2, 4');
  });

  /** Lays `element` out at `left`, `top` (jsdom lays nothing out). */
  const place = (element: HTMLElement, left: number, top: number) => {
    element.getBoundingClientRect = () =>
      ({
        left,
        top,
        width: 80,
        height: 30,
        right: left + 80,
        bottom: top + 30,
        x: left,
        y: top,
        toJSON: () => ({}),
      }) as DOMRect;
    return element;
  };

  it('wcall_areq10_the_arrows_move_between_the_verdict_s_buttons', () => {
    const { call } = mount({ events: [...ENDED] });
    call.emit(toConfirm());
    const confirm = place(screen.getByTestId('call-verdict-confirm'), 1000, 1000);
    const edit = place(screen.getByTestId('call-verdict-edit'), 1100, 1000);
    const discard = place(screen.getByTestId('call-verdict-discard'), 1200, 1000);
    confirm.focus();
    fireEvent.keyDown(confirm, { key: 'ArrowRight' });
    expect(document.activeElement).toBe(edit);
    fireEvent.keyDown(edit, { key: 'ArrowRight' });
    expect(document.activeElement).toBe(discard);
    fireEvent.keyDown(discard, { key: 'ArrowLeft' });
    expect(document.activeElement).toBe(edit);
  });

  it('wcall_areq10_the_arrows_keep_their_role_in_the_verdict_editor', () => {
    const { call } = mount({ events: [...ENDED] });
    call.emit(toConfirm());
    fireEvent.click(screen.getByTestId('call-verdict-edit'));
    const editor = place(screen.getByTestId('call-verdict-editor'), 1000, 900);
    place(screen.getByTestId('call-verdict-confirm'), 1000, 1000);
    editor.focus();
    fireEvent.keyDown(editor, { key: 'ArrowDown' });
    expect(document.activeElement).toBe(editor);
  });

  it('wcall_areq10_back_closes_the_verdict_editor_then_collapses_the_panel', () => {
    const onCollapse = vi.fn();
    const { call } = mount({ events: [...ENDED] }, { onCollapse });
    call.emit(toConfirm());
    fireEvent.click(screen.getByTestId('call-verdict-edit'));
    fireEvent.keyDown(screen.getByTestId('call-verdict-editor'), { key: 'Escape' });
    expect(screen.queryByTestId('call-verdict-editor')).toBeNull();
    expect(onCollapse).not.toHaveBeenCalled();
    // A remote's Back (webOS keyCode 461) collapses the panel; it never confirms.
    fireEvent.keyDown(screen.getByTestId('call-verdict-confirm'), {
      key: 'Unidentified',
      keyCode: 461,
    });
    expect(onCollapse).toHaveBeenCalledTimes(1);
    expect(screen.getByTestId('call-verdict').dataset['state']).toBe('to_confirm');
  });

  it('wcall_areq10_back_during_a_call_collapses_the_panel_and_never_hangs_up', () => {
    const onCollapse = vi.fn();
    mount({}, { onCollapse });
    fireEvent.keyDown(screen.getByTestId('call-hang-up'), { key: 'Escape' });
    expect(onCollapse).toHaveBeenCalledTimes(1);
    expect(screen.getByTestId('call-state').textContent).toMatch(/^Listening/);
  });

  it('a low confidence is shown first', () => {
    mount({
      events: [
        ...ENDED,
        toConfirm({ n: 1, text: 'First item.', confidence: 'high' }),
        toConfirm({ n: 2, text: 'Second item.', confidence: 'low' }),
      ],
    });
    const verdicts = screen.getAllByTestId('call-verdict');
    expect(verdicts[0]?.textContent).toContain('Low confidence');
    expect(verdicts[0]?.textContent).toContain('Second item.');
    expect(verdicts[1]?.textContent).toContain('High confidence');
  });

  it('a refused answer is said, and the verdict waits', async () => {
    mount({ events: [...ENDED, toConfirm()], verdictAnswerFails: true });
    fireEvent.click(screen.getByTestId('call-verdict-confirm'));
    await waitFor(() =>
      expect(screen.getByTestId('call-verdict-error').textContent).toContain(
        'The hub did not answer.',
      ),
    );
    expect(screen.getByTestId('call-verdict-confirm')).toBeTruthy();
  });
});

describe('an inbox voice mode call names its item (VCP-M1f; WCALL-AREQ6)', () => {
  it('vcp_1f_the_panel_and_the_bar_show_item_k_of_n', async () => {
    const call = createStandInCall({});
    const vm = createCallVM(call.services, {
      callId: 'call-1',
      title: 'Inbox by voice',
      answeredAt: STORY_ANSWERED_AT,
    });
    render(() => (
      <>
        <CallPanel vm={vm} brief="" facts={[]} />
        <CallBar vm={vm} onOpen={() => undefined} />
      </>
    ));
    expect(screen.queryByTestId('call-item')).toBeNull();
    expect(screen.queryByTestId('call-bar-item')).toBeNull();
    call.emit({ event: 'item', n: 2, of: 3, title: 'Rename the config key' });
    await waitFor(() =>
      expect(screen.getByTestId('call-item').textContent).toBe(
        'Item 2 of 3: Rename the config key',
      ),
    );
    expect(screen.getByTestId('call-bar-item').textContent).toBe(
      'Item 2 of 3: Rename the config key',
    );
  });
});
