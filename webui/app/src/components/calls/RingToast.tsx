/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The ring toast (specs/WebUI-PRD.md WCALL-AREQ1): every page of every open
 * tab shows each ringing call as a toast, top-right below the top bar
 * (POP-27, specs/Design-System/WebUI/modals-and-popups.md § 2.6), above the
 * other toasts and never over the top bar. It does not auto-dismiss: it
 * leaves when the ring ends, after its notice ("Answered on …", "Missed
 * call").
 *
 * - Each ring is an `alertdialog`, labelled by its title and described by
 *   its reason or situation, and announced once through an assertive live
 *   region (https://www.w3.org/TR/wai-aria-1.2/#alertdialog).
 * - Focus: a new ring moves the focus to Answer (Accept) only when no text
 *   field has it, so the ring never takes keystrokes. A key press that began
 *   before the focus moved, or within 500 ms of the move, does not activate
 *   Answer (WCALL-AREQ10; `lib/voice/calls/keys.ts`).
 * - `⌥⇧A` answers and `⌥⇧D` declines (Alt on Linux and Windows), matched by
 *   `KeyboardEvent.code` and acting only while a ring shows; otherwise the
 *   keys reach the page (on macOS, Option+Shift types "Å" and "Î").
 * - The tab title alternates with "Call: <title>" each second while it rings;
 *   with motion off (`ui.motion`), it reads "Call: <title>" for the whole
 *   ring, since a title that changes every second is a flashing effect.
 *
 * The toast draws no entrance animation, so `ui.motion` is honoured
 * trivially.
 */

import { For, Show, createEffect, createSignal, onCleanup, onMount } from 'solid-js';

import { format, t, type Msg } from '@agent-harbor/webui-shared/l10n';
import { motionEnabled } from '@agent-harbor/webui-shared/lib/motion';

import type { LaterChoice, RingsVM, ShownRing } from '~/lib/voice/calls/rings';
import { stillRinging } from '~/lib/voice/calls/rings';
import { createKeyPressGuard } from '~/lib/voice/calls/keys';
import { IncomingCall } from './IncomingCall';
import { LargeRingBanner, ringHeadline } from './large-screen/LargeRingBanner';

export const LATER_CHOICES: { choice: LaterChoice; label: Msg }[] = [
  { choice: '15m', label: t`In 15 minutes` },
  { choice: '1h', label: t`In 1 hour` },
  { choice: 'tomorrow_morning', label: t`Tomorrow morning` },
];

/** Why Answer is off on a page served without HTTPS (the microphone needs a secure context). */
export const HTTPS_NEEDED: Msg = t`Calls need HTTPS on this address.`;

/** The tab title while a call rings. */
function ringTabTitle(title: string): string {
  return format(t({ comment: 'title is the call title the agent wrote' })`Call: ${title}`);
}

export interface RingToastProps {
  vm: RingsVM;
  /** macOS shows ⌥⇧, others Alt+Shift. */
  platform?: 'mac' | 'other' | undefined;
  /** Where this browser explains allowing the microphone. */
  microphoneHelpUrl?: string | undefined;
  /** The document whose title alternates; tests pass their own. */
  document?: Document | undefined;
  /** The clock of the key-press guard, in milliseconds; tests pass their own. */
  now?: (() => number) | undefined;
  /**
   * Large-screen mode (WCALL-AREQ9): a ring is a banner across the top, never a
   * toast, and never moves the focus.
   */
  largeScreen?: (() => boolean) | undefined;
  /** In large-screen mode, the call is on the screen and shows the ring in its own flow. */
  inCall?: (() => boolean) | undefined;
}

/** A field that takes typing: the ring never takes the focus from one. */
export function isTextField(element: Element | null): boolean {
  if (!element) return false;
  if (element instanceof HTMLTextAreaElement || element instanceof HTMLSelectElement) return true;
  if (element instanceof HTMLInputElement) {
    return ![
      'button',
      'checkbox',
      'radio',
      'submit',
      'reset',
      'range',
      'color',
      'file',
      'image',
    ].includes(element.type);
  }
  // jsdom does not implement isContentEditable: only `true` counts.
  return element instanceof HTMLElement && element.isContentEditable === true;
}

/** The ring shortcut a key event is, or none. */
export function ringShortcut(
  event: Pick<KeyboardEvent, 'altKey' | 'shiftKey' | 'ctrlKey' | 'metaKey' | 'code'>,
): 'answer' | 'decline' | undefined {
  if (!event.altKey || !event.shiftKey || event.ctrlKey || event.metaKey) return undefined;
  if (event.code === 'KeyA') return 'answer';
  if (event.code === 'KeyD') return 'decline';
  return undefined;
}

function PhoneIcon() {
  return (
    <svg
      class="size-4 flex-none"
      viewBox="0 0 16 16"
      fill="none"
      stroke="currentColor"
      stroke-width="1.5"
      aria-hidden="true"
    >
      <path d="M5.6 2.5 4 2.5c-.8 0-1.5.7-1.4 1.5.5 5 4.4 8.9 9.4 9.4.8.1 1.5-.6 1.5-1.4v-1.6l-2.6-1-1.3 1.3a7 7 0 0 1-3.3-3.3L7.6 6 6.6 3.4z" />
    </svg>
  );
}

export function RingToast(props: RingToastProps) {
  const doc = () => props.document ?? document;
  const keys = () =>
    props.platform === 'mac'
      ? { answer: '⌥⇧A', decline: '⌥⇧D' }
      : { answer: 'Alt+Shift+A', decline: 'Alt+Shift+D' };
  const ringingItems = () => props.vm.shown().filter(stillRinging);
  const answerButtons = new Map<string, HTMLElement>();
  const announced = new Set<string>();
  const [announcement, setAnnouncement] = createSignal('');
  // Keeps a key that was down as the ring took the focus from answering.
  const guard = createKeyPressGuard(props.now ?? (() => performance.now()));
  const answerFromHere = (id: string) => {
    if (guard.blocksActivation()) return;
    void props.vm.answer(id);
  };

  // A new ring is announced once, and takes the focus only from no text field.
  createEffect(() => {
    for (const item of props.vm.shown()) {
      const id = item.ring.ringId;
      if (announced.has(id)) continue;
      announced.add(id);
      setAnnouncement(ringHeadline(item.ring.kind === 'urgent_call', item.ring.title));
      queueMicrotask(() => {
        // In large-screen mode a ring never moves the focus (WCALL-AREQ9).
        if (!props.largeScreen?.() && !isTextField(doc().activeElement)) {
          const answer = answerButtons
            .get(id)
            ?.querySelector<HTMLButtonElement>('button:not([disabled])');
          if (answer) {
            answer.focus();
            guard.focusMoved();
          }
        }
      });
    }
  });

  // The shortcuts act only while a ring shows; otherwise the keys reach the page.
  onMount(() => {
    const onKey = (event: KeyboardEvent) => {
      guard.keyDown(event.code, event.repeat);
      const shortcut = ringShortcut(event);
      const first = ringingItems()[0];
      if (!shortcut || !first) return;
      event.preventDefault();
      event.stopPropagation();
      if (shortcut === 'answer') void props.vm.answer(first.ring.ringId);
      else void props.vm.decline(first.ring.ringId);
    };
    // Space activates a button on its release: an early press's release must
    // not reach Answer either.
    const onKeyUp = (event: KeyboardEvent) => {
      if (guard.keyUp(event.code)) event.preventDefault();
    };
    doc().defaultView?.addEventListener('keydown', onKey, { capture: true });
    doc().defaultView?.addEventListener('keyup', onKeyUp, { capture: true });
    onCleanup(() => {
      doc().defaultView?.removeEventListener('keydown', onKey, { capture: true });
      doc().defaultView?.removeEventListener('keyup', onKeyUp, { capture: true });
    });
  });

  // The tab title (WCALL-AREQ1, and ux-home's motion rule).
  createEffect(() => {
    const first = ringingItems()[0];
    if (!first) return;
    const original = doc().title;
    const ringTitle = ringTabTitle(first.ring.title);
    if (!motionEnabled()) {
      doc().title = ringTitle;
      onCleanup(() => {
        doc().title = original;
      });
      return;
    }
    let showRing = true;
    doc().title = ringTitle;
    const timer = setInterval(() => {
      showRing = !showRing;
      doc().title = showRing ? ringTitle : original;
    }, 1000);
    onCleanup(() => {
      clearInterval(timer);
      doc().title = original;
    });
  });

  return (
    <>
      <div class="sr-only" aria-live="assertive" data-testid="call-ring-announcement">
        {announcement()}
      </div>
      <Show when={props.vm.shown().length > 0 && !props.largeScreen?.()}>
        <div
          class="pointer-events-none fixed end-4 z-50 flex w-[360px] max-w-[calc(100vw-2rem)] flex-col gap-2"
          style={{ top: 'calc(max(var(--window-titlebar-height, 0px), 2.75rem) + 0.5rem)' }}
          data-testid="call-ring-toasts"
        >
          {/* Keyed by ring id: the ViewModel replaces a ring's object on every
              change, and a toast must keep its DOM (and its focus) across them. */}
          <For each={props.vm.shown().map(shown => shown.ring.ringId)}>
            {id => {
              const item = () => currentItem(props.vm, id);
              const urgent = () => item()?.ring.kind === 'urgent_call';
              return (
                <Show when={item()}>
                  {current => (
                    <section
                      ref={element => answerButtons.set(id, element)}
                      role="alertdialog"
                      aria-labelledby={`call-ring-${id}-title`}
                      aria-describedby={`call-ring-${id}-description`}
                      class={`pointer-events-auto flex gap-3 rounded-lg border bg-surface-popup p-3 shadow-lg ${urgent() ? 'border-status-error' : 'border-bdr-popup'}`}
                      data-testid="call-ring-toast"
                      data-ring-id={id}
                    >
                      <span class={urgent() ? 'text-status-error' : 'text-primary'}>
                        <PhoneIcon />
                      </span>
                      <div class="min-w-0 flex-1">
                        <IncomingCall
                          kind={urgent() ? 'urgent' : 'call_request'}
                          ring={{
                            call_id: id,
                            title: current().ring.title,
                            situation: current().ring.situation,
                            why_now: current().ring.whyNow,
                            talker: '',
                          }}
                          whoAsks={current().ring.whoAsks}
                          reason={
                            current().ring.reason ? reasonText(current().ring.reason!) : undefined
                          }
                          firstQuestion={current().ring.firstQuestion}
                          notice={current().notice}
                          busy={current().busy}
                          answerDisabledReason={
                            props.vm.secureContext ? undefined : format(HTTPS_NEEDED)
                          }
                          shortcuts={keys()}
                          microphoneHelpUrl={props.microphoneHelpUrl}
                          laterChoices={LATER_CHOICES}
                          onLaterChoice={choice => void props.vm.later(id, choice)}
                          answer={() => answerFromHere(id)}
                          decline={() => void props.vm.decline(id)}
                          later={() => void props.vm.later(id, '15m')}
                          textMe={() => void props.vm.textMe(id)}
                          titleId={`call-ring-${id}-title`}
                          descriptionId={`call-ring-${id}-description`}
                        />
                      </div>
                    </section>
                  )}
                </Show>
              );
            }}
          </For>
        </div>
      </Show>
      <Show when={props.largeScreen?.() && !props.inCall?.() && ringingItems().length > 0}>
        <div
          class="fixed inset-x-[5vw] top-[5vh] z-[70] flex flex-col gap-[1vw]"
          data-display="large"
          data-testid="large-ring-banners"
        >
          <For each={ringingItems()}>
            {item => (
              <LargeRingBanner
                kind={item.ring.kind === 'urgent_call' ? 'urgent' : 'call_request'}
                title={item.ring.title}
                whyNow={item.ring.whyNow}
                answer={() => answerFromHere(item.ring.ringId)}
                decline={() => void props.vm.decline(item.ring.ringId)}
              />
            )}
          </For>
        </div>
      </Show>
    </>
  );
}

/** The shown ring with this id now (the `For` item is the one it started with). */
function currentItem(vm: RingsVM, ringId: string): ShownRing | undefined {
  return vm.shown().find(item => item.ring.ringId === ringId);
}

const REASON_TEXT: Record<string, Msg> = {
  irreversible_soon: t`Something irreversible is about to happen.`,
  security_or_secret: t`A security problem or a leaked secret.`,
  production_impact: t`A live service or a release is failing.`,
  spend_running: t`Money is being spent while work is blocked.`,
  fleet_blocked: t`Several sessions are blocked on one decision.`,
  deadline_at_risk: t`A deadline you set is at risk.`,
  asked_to_be_called: t`You asked to be called about this.`,
};

/** An urgent call's reason from the closed list, in plain words
 * (specs/Voice-Channel.md § What counts as urgent). */
export function reasonText(reason: string): string {
  const known = REASON_TEXT[reason];
  return known ? format(known) : reason;
}
