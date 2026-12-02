/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The call this tab answered, held by the app shell (specs/WebUI-PRD.md
 * WCALL-AREQ4: "The call belongs to the app shell, not to the page"). It
 * builds the call's ViewModel and starts its media. It shows the call panel
 * as an overlay at the right, or the call bar once collapsed, so moving to
 * another page of the app keeps the call.
 *
 * The microphone the answer opened (the permission, WCALL-AREQ3) is released
 * once the media has its own, or when the call ends. The media is closed
 * when the call ends, whoever ended it. An ended call stays on screen, saying
 * why, until the user closes it.
 */

import { createEffect, createSignal, onCleanup, Show, type JSX } from 'solid-js';
import { Portal } from 'solid-js/web';

import { createCallVM } from '../../lib/voice/calls/call';
import type { AnsweredCallServices } from '../../lib/voice/calls/answered';
import type { CallMedia } from '../../lib/voice/calls/media';
import { createCallActivation } from '../../lib/voice/calls/activation';
import type { AnsweredCall } from '../../lib/voice/calls/rings';
import { CallBar, CallPanel, type CallMicrophoneState } from './CallPanel';

export interface ActiveCallProps {
  answered: AnsweredCall;
  services: AnsweredCallServices;
  /** The user closed an ended call: the shell forgets it. */
  onDismiss: () => void;
  /** Settings → Calls → Show call timings. */
  showTimings?: boolean | undefined;
  /**
   * The shell's bottom band, above the status bar, where the collapsed call
   * bar is a row (WCALL-AREQ4). Absent: the bar sits at the window's bottom.
   */
  barMount?: (() => HTMLElement | undefined) | undefined;
}

export function ActiveCall(props: ActiveCallProps): JSX.Element {
  const answered = props.answered;
  let released = false;
  const releaseAnswerMicrophone = () => {
    if (released) return;
    released = true;
    answered.releaseMicrophone();
  };
  // The media and the ViewModel refer to each other (the call's end closes the
  // media; a failed microphone hangs the call up), so the media is held here.
  const held: { media?: CallMedia | undefined } = {};
  const vm = createCallVM(props.services.call, {
    callId: answered.callId,
    title: answered.ring.title,
    onEnded: () => {
      held.media?.close();
      releaseAnswerMicrophone();
    },
  });
  const media = props.services.startMedia?.(answered.callId, why => {
    // The media went away: the hub ends the call (`client_closed`) and its
    // stream says so; a microphone that failed is hung up from here.
    if (why === 'microphone_failed') void vm.hangUp();
  });
  held.media = media;
  if (!media) releaseAnswerMicrophone();
  // The activation mode drives which frames go up; it is remembered per browser.
  let storage: Storage | undefined;
  try {
    storage = typeof window === 'undefined' ? undefined : window.localStorage;
  } catch {
    storage = undefined;
  }
  const activation = media ? createCallActivation(media, storage) : undefined;
  createEffect(() => {
    const state = media?.microphone();
    if (state && state !== 'starting') releaseAnswerMicrophone();
  });
  onCleanup(() => {
    media?.close();
    releaseAnswerMicrophone();
  });

  const [collapsed, setCollapsed] = createSignal(false);
  const microphone = (): CallMicrophoneState => {
    const state = media?.microphone();
    if (!state) return 'unavailable';
    if (state === 'starting') return 'live';
    return state;
  };
  const ended = () => vm.endedReason() !== undefined;

  return (
    <Show
      when={!collapsed() || ended()}
      fallback={
        <Show
          when={props.barMount?.()}
          fallback={
            <div class="fixed inset-x-0 bottom-0 z-40" data-testid="active-call-bar">
              <CallBar vm={vm} microphone={microphone()} onOpen={() => setCollapsed(false)} />
            </div>
          }
        >
          {mount => (
            <Portal mount={mount()}>
              <div data-testid="active-call-bar">
                <CallBar vm={vm} microphone={microphone()} onOpen={() => setCollapsed(false)} />
              </div>
            </Portal>
          )}
        </Show>
      }
    >
      <aside
        class="fixed bottom-0 right-0 z-40 flex w-[380px] max-w-full flex-col border-l border-default shadow-lg"
        style={{ top: 'calc(max(var(--window-titlebar-height, 0px), 2.75rem))' }}
        data-testid="active-call-panel"
      >
        <div class="min-h-0 flex-1">
          <CallPanel
            vm={vm}
            brief={answered.ring.situation}
            microphone={microphone()}
            showTimings={props.showTimings}
            activation={ended() ? undefined : activation}
            onCollapse={ended() ? undefined : () => setCollapsed(true)}
          />
        </div>
        <Show when={ended()}>
          <div class="border-t border-default bg-surface-page p-2 text-right">
            <button
              type="button"
              class="inline-flex h-8 items-center rounded-md border border-default px-3 text-[13px] font-semibold text-primary focus-visible:outline-none focus-visible:ring-2"
              onClick={() => props.onDismiss()}
              data-testid="active-call-close"
            >
              Close
            </button>
          </div>
        </Show>
      </aside>
    </Show>
  );
}
