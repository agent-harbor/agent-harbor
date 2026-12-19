/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The call this tab answered, held by the app shell (specs/WebUI-PRD.md
 * WCALL-AREQ4: "The call belongs to the app shell, not to the page"). It
 * builds the call's ViewModel and starts its media. It shows the call panel
 * in the right sidebar's place on a page that shows one, or as an overlay of
 * the same width at the right on a page that doesn't (the place is lent by
 * the shared shell's RightSidebarSlot), or the call bar once collapsed, so
 * moving to another page of the app keeps the call.
 *
 * The microphone the answer opened (the permission, WCALL-AREQ3) is released
 * once the media has its own, or when the call ends. The media is closed
 * when the call ends, whoever ended it. An ended call stays on screen, saying
 * why, until the user closes it.
 */

import { createEffect, createSignal, onCleanup, Show, type JSX } from 'solid-js';
import { Portal } from 'solid-js/web';

import { format, t } from '@agent-harbor/webui-shared/l10n';

import { createCallVM, type CallVM } from '../../lib/voice/calls/call';
import type { AnsweredCallServices } from '../../lib/voice/calls/answered';
import type { CallMedia } from '../../lib/voice/calls/media';
import { createCallActivation } from '../../lib/voice/calls/activation';
import type { AnsweredCall } from '../../lib/voice/calls/rings';
import { CallBar, CallPanel, type CallMicrophoneState } from './CallPanel';
import { LargeScreenCall } from './large-screen/LargeScreenCall';
import { isBackKey, moveFocusByArrow } from '~/lib/voice/calls/keys';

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
  /**
   * The right sidebar's place, lent while the panel is open (WCALL-AREQ4):
   * the panel renders there, or as an overlay when there is none.
   */
  panelPlace?: (() => HTMLElement | undefined) | undefined;
  /** Whether the panel is open (not collapsed into the bar), so it wants a place. */
  onPanelOpen?: ((open: boolean) => void) | undefined;
  /** Large-screen mode on this device (WCALL-AREQ9): the call alone, over the page. */
  largeScreen?: (() => boolean) | undefined;
  /** In large-screen mode, a ring while the call shows: a banner in the call's flow. */
  ring?: JSX.Element | undefined;
  /** The call's ViewModel, shared with the shell's pages; `undefined` once it is gone. */
  onCallVM?: ((vm: CallVM | undefined) => void) | undefined;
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
  props.onCallVM?.(vm);
  onCleanup(() => props.onCallVM?.(undefined));
  // The call captures from the microphone the answer opened (asked once).
  const media = props.services.startMedia?.(
    answered.callId,
    why => {
      // The media went away: the hub ends the call (`client_closed`) and its
      // stream says so; a microphone that failed is hung up from here.
      if (why === 'microphone_failed') void vm.hangUp();
    },
    answered.microphone,
  );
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
  // Show on… sends this call; the list leaves out this tab, which carries its audio.
  const showOnServices = props.services.showOn;
  const showOn = showOnServices
    ? {
        targets: () => showOnServices.targets(),
        show: (surfaceId: string) => showOnServices.show(answered.callId, surfaceId),
      }
    : undefined;
  const panelOpen = () => !collapsed() || ended();
  createEffect(() => props.onPanelOpen?.(panelOpen()));
  onCleanup(() => props.onPanelOpen?.(false));

  const panelBody = () => (
    <>
      <div class="min-h-0 flex-1">
        <CallPanel
          vm={vm}
          brief={answered.ring.situation}
          microphone={microphone()}
          showTimings={props.showTimings}
          activation={ended() ? undefined : activation}
          showOn={ended() ? undefined : showOn}
          onCollapse={ended() ? undefined : () => setCollapsed(true)}
        />
      </div>
      <Show when={ended()}>
        <div class="border-t border-default bg-surface-page p-2 text-end">
          <button
            type="button"
            class="inline-flex h-8 items-center rounded-md border border-default px-3 text-[13px] font-semibold text-primary focus-ring"
            onClick={() => props.onDismiss()}
            data-testid="active-call-close"
          >
            {format(t({ ctx: 'verb' })`Close`)}
          </button>
        </div>
      </Show>
    </>
  );

  const docked = () => (
    <Show
      when={panelOpen()}
      fallback={
        <Show
          when={props.barMount?.()}
          fallback={
            <div class="fixed inset-x-0 bottom-0 z-40" data-testid="active-call-bar">
              <CallBar
                vm={vm}
                microphone={microphone()}
                onOpen={() => setCollapsed(false)}
                onToggleMute={activation ? () => activation.toggle() : undefined}
              />
            </div>
          }
        >
          {mount => (
            <Portal mount={mount()}>
              <div data-testid="active-call-bar">
                <CallBar
                  vm={vm}
                  microphone={microphone()}
                  onOpen={() => setCollapsed(false)}
                  onToggleMute={activation ? () => activation.toggle() : undefined}
                />
              </div>
            </Portal>
          )}
        </Show>
      }
    >
      <Show
        when={props.panelPlace?.()}
        keyed
        fallback={
          <aside
            class="fixed bottom-0 end-0 z-40 flex w-[380px] max-w-full flex-col border-s border-default shadow-lg"
            style={{ top: 'calc(max(var(--window-titlebar-height, 0px), 2.75rem))' }}
            data-testid="active-call-panel"
            data-placement="overlay"
          >
            {panelBody()}
          </aside>
        }
      >
        {place => (
          // The portal's own box adds nothing to the sidebar's column layout.
          <Portal mount={place} ref={el => (el.style.display = 'contents')}>
            <section
              class="flex min-h-0 flex-1 flex-col"
              aria-label={format(t({ ctx: 'noun' })`Call`)}
              data-testid="active-call-panel"
              data-placement="sidebar"
            >
              {panelBody()}
            </section>
          </Portal>
        )}
      </Show>
    </Show>
  );
  // Large-screen mode shows the call alone, over the page: no panel, no bar.
  // Back from the call leaves it for the docked call (WCALL-AREQ9); the
  // device's setting stays on for the next call.
  const [leftLarge, setLeftLarge] = createSignal(false);
  const large = () => props.largeScreen?.() === true && !leftLarge();
  let overlay: HTMLDivElement | undefined;
  // In large-screen mode the page always has the focus (WCALL-AREQ10): the
  // overlay holds it until one of its controls takes it, and takes it back
  // when it falls to the page, so the remote's keys always reach the call.
  const holdFocus = () =>
    queueMicrotask(() => {
      if (!overlay || !large()) return;
      const active = document.activeElement;
      if (!active || active === document.body) overlay.focus();
    });
  createEffect(() => {
    if (large()) holdFocus();
  });
  return (
    <Show when={large()} fallback={docked()}>
      <div
        ref={overlay}
        class="fixed inset-0 z-[60] overflow-auto bg-surface-page"
        tabIndex={-1}
        onFocusOut={holdFocus}
        // The arrows always move the focus here (WCALL-AREQ10); Back leaves the
        // mode, after an open editor has handled it, and never hangs up.
        onKeyDown={event => {
          if (moveFocusByArrow(event, event.currentTarget)) return;
          if (event.defaultPrevented || !isBackKey(event)) return;
          event.preventDefault();
          setLeftLarge(true);
        }}
        data-testid="active-call-large"
      >
        <LargeScreenCall vm={vm} microphone={microphone()} ring={props.ring} />
        <Show when={ended()}>
          <div class="flex justify-center pb-[5vh]" data-display="large">
            <button
              type="button"
              class="inline-flex min-h-[3.75vw] items-center rounded-lg border-[0.2vw] border-border-interactive bg-surface-page px-[1.5vw] text-[1.667vw] font-semibold text-primary focus-ring"
              onClick={() => props.onDismiss()}
              data-testid="active-call-large-close"
            >
              {format(t({ ctx: 'verb' })`Close`)}
            </button>
          </div>
        </Show>
      </div>
    </Show>
  );
}
