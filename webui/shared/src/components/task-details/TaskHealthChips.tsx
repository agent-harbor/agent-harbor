/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * TaskHealthChips component (Session-Analytics M4, M7).
 *
 * Renders the two session-health chips on the Task Details header:
 * - **N halts prevented** — opens the halts popup
 *   (`specs/Session-Viewer-Status-Bar.md` SVSB-AREQ19, § Halts popup) in the
 *   shared popup surface, anchored to the chip: the session's published
 *   leaves by name, the same rows as the TUI's popup, and last
 *   `Open analytics`, which deep-links to the Session Analytics session view
 *   (where the chip itself went before). No symbol before the count (the
 *   operator 2026-11-19, as the TUI's row).
 * - **N changes recorded · S MB** — opens the AgentHarborFS Snapshot Browser
 *   (no symbol before the count either, the operator 2026-11-19).
 *
 * Pure view: all counts/labels/rows/deep-link intents come from the
 * `task-health-chips-vm` ViewModel (the rows from `halts-popup-vm`, which
 * takes every name from the server's leaf table); this component maps
 * semantic state to styling and forwards activation as a navigation intent.
 *
 * The popup follows the other status-row popups (`StatusRowChips`;
 * `specs/Design-System/WebUI/modals-and-popups.md` POP-11, POP-12): placed
 * by the shared `anchoredPopupPosition` beside its chip (above it at the
 * bottom of the page), portalled out of the card, a labelled `dialog` that
 * takes the focus; `Esc` and a click outside close it, `Esc` returning the
 * focus to the chip.
 */

import { For, Show, createEffect, createSignal, createUniqueId, onCleanup } from 'solid-js';
import { Portal } from 'solid-js/web';

import { format, t } from '../../l10n';
import {
  anchoredPopupPosition,
  anchoredPopupStyle,
  followAnchor,
  type AnchoredPopupPosition,
} from '../../lib/popup-position.js';
import { haltsPopupTitle } from '../../viewmodel/halts-popup-vm.js';
import type {
  TaskHealthChips as TaskHealthChipsVM,
  HealthChipNavIntent,
} from '../../viewmodel/task-health-chips-vm.js';

/** The halts popup's width: the status-row popups' (POP-7). */
const HALTS_POPUP_WIDTH_PX = 352;

export interface TaskHealthChipsProps {
  /** The derived chips from `deriveTaskHealthChips`. */
  chips: TaskHealthChipsVM;
  /** Called when a chip is activated, with its deep-link navigation intent. */
  onActivate: (intent: HealthChipNavIntent) => void;
  /**
   * Show a chip only when its count is above zero (the status bar shows the
   * halts prevented and the snapshots recorded only when relevant).
   */
  hideEmpty?: boolean;
  /**
   * Only one of the chips: the instructions card's centre group shows each
   * in its own place (the operator, 2026-11-19).
   */
  only?: 'halts' | 'changes';
  /**
   * The halts popup opened: the page asks for the leaf table then (it is the
   * same for every session, so once is enough).
   */
  onHaltsPopupOpen?: () => void;
}

export const TaskHealthChips = (props: TaskHealthChipsProps) => {
  const popupId = `halts-popup-${createUniqueId()}`;
  const [haltsOpen, setHaltsOpen] = createSignal(false);
  const [position, setPosition] = createSignal<AnchoredPopupPosition>({
    top: 0,
    left: 0,
    width: HALTS_POPUP_WIDTH_PX,
    maxHeight: 0,
  });
  let haltsChip: HTMLButtonElement | undefined;
  let popupRef: HTMLDivElement | undefined;

  const close = (returnFocus: boolean) => {
    setHaltsOpen(false);
    if (returnFocus) haltsChip?.focus();
  };
  const toggleHalts = () => {
    if (haltsOpen()) {
      close(true);
      return;
    }
    setHaltsOpen(true);
    props.onHaltsPopupOpen?.();
  };

  // While the popup is open: it follows its chip, takes the focus, and Esc or
  // a click outside it closes it.
  createEffect(() => {
    if (!haltsOpen() || typeof document === 'undefined') return;
    const place = (height?: number) => {
      if (!haltsChip) return;
      setPosition(
        anchoredPopupPosition(haltsChip, HALTS_POPUP_WIDTH_PX, {
          ...(height !== undefined ? { height } : {}),
        }),
      );
    };
    place();
    const stopFollowing = followAnchor(
      () => haltsChip,
      place,
      () => popupRef,
    );
    const onPointerDown = (event: PointerEvent) => {
      const target = event.target as Node | null;
      if (target && (popupRef?.contains(target) || haltsChip?.contains(target))) return;
      close(false);
    };
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key !== 'Escape') return;
      event.preventDefault();
      event.stopPropagation();
      close(true);
    };
    document.addEventListener('pointerdown', onPointerDown, true);
    document.addEventListener('keydown', onKeyDown, true);
    // The popup is in the document once this effect has run: its first
    // control (`Open analytics`) takes the focus.
    queueMicrotask(() => {
      if (!popupRef?.isConnected) return;
      (popupRef.querySelector<HTMLElement>('button') ?? popupRef).focus();
    });
    onCleanup(() => {
      document.removeEventListener('pointerdown', onPointerDown, true);
      document.removeEventListener('keydown', onKeyDown, true);
      stopFollowing();
    });
  });

  const chipClass =
    'inline-flex min-w-0 items-center gap-1 rounded-full border border-bdr-subtle bg-surface-hover px-2 py-0.5 text-xs text-secondary transition-colors hover:border-brand-primary/50 hover:text-heading focus:outline-none focus-ring';

  return (
    <div
      class="flex min-w-0 flex-shrink-0 flex-wrap items-center gap-1 sm:gap-2"
      data-testid="task-health-chips"
    >
      <Show
        when={
          props.only !== 'changes' && (!props.hideEmpty || props.chips.haltsPrevented.count > 0)
        }
      >
        <button
          type="button"
          ref={element => (haltsChip = element)}
          class={chipClass}
          data-testid={props.chips.haltsPrevented.testId}
          data-nav-target={props.chips.haltsPrevented.nav.target}
          data-nav-route={props.chips.haltsPrevented.nav.route}
          title={format(t`Show what the halts prevented were (the halts popup)`)}
          aria-label={props.chips.haltsPrevented.label}
          aria-haspopup="dialog"
          aria-expanded={haltsOpen()}
          aria-controls={haltsOpen() ? popupId : undefined}
          onClick={toggleHalts}
        >
          <span>{props.chips.haltsPrevented.label}</span>
        </button>
        <Show when={haltsOpen()}>
          {/* Portalled: the instruction card is a size container, which would
              offset a fixed popup from its chip (and clip it). */}
          <Portal>
            <div
              ref={element => (popupRef = element)}
              id={popupId}
              role="dialog"
              aria-modal="true"
              aria-labelledby={`${popupId}-title`}
              tabindex="-1"
              data-testid="halts-popup"
              class="popup-surface fixed z-50 max-h-[70vh] overflow-y-auto p-3 text-[13px] focus:outline-none"
              style={anchoredPopupStyle(position())}
            >
              <h3 id={`${popupId}-title`} class="popup-section-label px-0 pb-1">
                {haltsPopupTitle()}
              </h3>
              <For each={props.chips.haltsPrevented.popupRows}>
                {row => (
                  <Show
                    when={row.kind === 'openAnalytics'}
                    fallback={
                      <p
                        data-halts-popup-row={row.kind}
                        data-headed={row.headed ? 'true' : undefined}
                        class={
                          row.kind === 'heading'
                            ? 'mt-1 font-semibold text-heading'
                            : row.kind === 'leaf'
                              ? `tabular-nums text-heading ${row.headed ? 'ps-3' : ''}`
                              : row.kind === 'note'
                                ? 'popup-item-meta ps-3'
                                : 'text-muted'
                        }
                      >
                        {row.text}
                      </p>
                    }
                  >
                    <button
                      type="button"
                      data-halts-popup-row={row.kind}
                      class="mt-2 font-semibold text-brand-primary hover:underline focus:outline-none focus-ring"
                      onClick={() => {
                        close(false);
                        props.onActivate(props.chips.haltsPrevented.nav);
                      }}
                    >
                      {row.text}
                    </button>
                  </Show>
                )}
              </For>
            </div>
          </Portal>
        </Show>
      </Show>
      <Show
        when={props.only !== 'halts' && (!props.hideEmpty || props.chips.changesRecorded.count > 0)}
      >
        <button
          type="button"
          class={chipClass}
          data-testid={props.chips.changesRecorded.testId}
          data-nav-target={props.chips.changesRecorded.nav.target}
          data-nav-route={props.chips.changesRecorded.nav.route}
          title={format(t`Manage recorded changes and reclaim disk space`)}
          aria-label={props.chips.changesRecorded.label}
          onClick={() => props.onActivate(props.chips.changesRecorded.nav)}
        >
          <span>{props.chips.changesRecorded.label}</span>
        </button>
      </Show>
    </div>
  );
};
