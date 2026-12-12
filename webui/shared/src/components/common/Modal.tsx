/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Modal -- the one frame of every centred modal dialog (POP-17, POP-19 to
 * POP-23 of specs/Design-System/WebUI/modals-and-popups.md): the backdrop,
 * the popup surface at the modal radius, a header with the title (16 px 600
 * sans) and a 28 px close icon button, a scrolling body and a footer whose
 * actions sit at the right (`.btn` buttons, the primary last).
 *
 * Behaviour: the panel is a `dialog` with `aria-modal`, named by its title;
 * focus moves into it on open (unless something inside already took it) and
 * back to the trigger on close; Escape closes the top-most modal only (a
 * nested one, such as the account picker over Advanced Launch, closes first),
 * in the bubble phase and only when nothing inside consumed the key, and is
 * consumed so page-level handlers do not act on it; a click on the backdrop
 * closes it. `dismissible={false}` (an operation in flight) ignores Escape,
 * the backdrop and disables the close button.
 *
 * `animateSize`: the panel's height follows its content smoothly (a tree
 * of details opening and closing, Design-System.md "Motion" → Size
 * changes) and, once open, its top edge stays where it opened, so the row
 * the user clicked does not move; it grows downward and moves up only when
 * the viewport's bottom margin stops it (then the body scrolls).
 *
 * The panel sets its own sans family, size and weight, so a dialog mounted
 * under a `font-mono` ancestor (the task page's composer) does not inherit
 * them.
 */

import {
  Show,
  children,
  createSignal,
  createUniqueId,
  onCleanup,
  onMount,
  type JSX,
} from 'solid-js';
import { Portal } from 'solid-js/web';

import { format, t } from '../../l10n';
import { animateHeightChanges } from '../../lib/motion.js';
import { barIconButtonClass } from '../task-details/bar-icon-button.js';

/** The widths of POP-19: 448, 672, 896 and 1024 px (never wider than the viewport less 32 px). */
const WIDTH = {
  sm: 'max-w-md',
  md: 'max-w-2xl',
  lg: 'max-w-4xl',
  xl: 'max-w-5xl',
} as const;

export type ModalSize = keyof typeof WIDTH;

/** "Close": the accessible name of a button that closes a dialog or a list. */
export const closeLabel = (): string => format(t({ ctx: 'verb' })`Close`);

/** The open modals, the top-most last: only it answers Escape. */
const openModals: symbol[] = [];
/** Each open modal's panel, for `isTopModal`. */
const panels = new Map<symbol, () => HTMLElement | undefined>();

/**
 * Whether `panel` is the top-most open modal's: a dialog with its own key
 * model (`closeOnEscape={false}`) answers a key only then, wherever the
 * focus is (the body included), so a modal stacked above it keeps its keys.
 */
export function isTopModal(panel: Element | null | undefined): boolean {
  const top = openModals[openModals.length - 1];
  return !!panel && top !== undefined && panels.get(top)?.() === panel;
}

export interface ModalProps {
  /** The title (the dialog's accessible name unless `ariaLabel` is given). */
  title: JSX.Element;
  /** An optional one-line subtitle under the title. */
  subtitle?: JSX.Element;
  /** Content before the title in the header (a status chip). */
  headerStart?: JSX.Element;
  /** Actions between the title and the close button (Copy, a view switch). */
  headerActions?: JSX.Element;
  /** The footer's right aligned actions; no footer when absent. */
  footer?: JSX.Element;
  /** A hint at the footer's left (key hints, an estimate). */
  footerStart?: JSX.Element;
  /** The body. */
  children?: JSX.Element;
  /** Content after the panel (a modal opened from this one). */
  after?: JSX.Element;
  onClose: () => void;
  size?: ModalSize;
  /** False while an operation is in flight: Escape, the backdrop and × do nothing. */
  dismissible?: boolean;
  /** False for a dialog a stray click must not close (a destructive confirm, a secret shown once). */
  closeOnBackdrop?: boolean;
  /** False when the dialog handles Escape itself (its own key model). */
  closeOnEscape?: boolean;
  /** The body's padding and layout; `px-5 py-4` when absent. */
  bodyClass?: string;
  /** Extension classes on the panel. */
  class?: string;
  /** The accessible name, when the title is not a good one. */
  ariaLabel?: string;
  /** The close button's accessible name; "Close" when absent. */
  closeLabel?: string;
  panelRef?: (el: HTMLDivElement) => void;
  onKeyDown?: JSX.EventHandlerUnion<HTMLDivElement, KeyboardEvent>;
  /** data-testid of the panel, the backdrop and the close button. */
  testId?: string;
  backdropTestId?: string;
  closeTestId?: string;
  /** Extension attributes on the panel (data-*). */
  panelAttrs?: Record<string, string | undefined>;
  /**
   * The panel's height animates as its content changes and its top edge
   * stays where the dialog opened (it grows downward). The children are
   * wrapped in one block inside the body, so `bodyClass` is the body's
   * padding; lay the children out in a child of their own.
   */
  animateSize?: boolean;
}

export function Modal(props: ModalProps): JSX.Element {
  const titleId = createUniqueId();
  const me = Symbol('modal');
  const dismissible = () => props.dismissible !== false;
  let panel: HTMLDivElement | undefined;
  let body: HTMLDivElement | undefined;
  let content: HTMLDivElement | undefined;
  let topSpacer: HTMLDivElement | undefined;
  /** With `animateSize`, the panel's top once open (px below the backdrop's padding). */
  const [pinnedTop, setPinnedTop] = createSignal<number | undefined>();
  // Each slot resolved once: reading a JSX prop twice would build it twice.
  const headerStart = children(() => props.headerStart);
  const subtitle = children(() => props.subtitle);
  const headerActions = children(() => props.headerActions);
  const footerStart = children(() => props.footerStart);
  const footer = children(() => props.footer);
  // The trigger, read before anything inside the dialog takes focus.
  const returnFocus: Element | null =
    typeof document === 'undefined' ? null : document.activeElement;

  const onKey = (event: KeyboardEvent) => {
    if (event.key !== 'Escape' || event.defaultPrevented) return;
    if (openModals[openModals.length - 1] !== me || props.closeOnEscape === false) return;
    event.preventDefault();
    if (dismissible()) props.onClose();
  };

  onMount(() => {
    openModals.push(me);
    panels.set(me, () => panel);
    document.addEventListener('keydown', onKey);
    queueMicrotask(() => {
      if (panel && !panel.contains(document.activeElement)) panel.focus({ preventScroll: true });
    });
    if (props.animateSize && panel && content) {
      // Opened centred; from the first frame on, the top stays where it is
      // on screen (re-pinned after each change, as the bottom margin may
      // have pushed it up).
      const pin = () => setPinnedTop(topSpacer?.getBoundingClientRect().height);
      onCleanup(animateHeightChanges(panel, content, { clip: body, holdEdge: pin }));
      if (typeof requestAnimationFrame === 'function') requestAnimationFrame(pin);
      else pin();
    }
  });
  onCleanup(() => {
    const index = openModals.indexOf(me);
    if (index >= 0) openModals.splice(index, 1);
    panels.delete(me);
    if (typeof document === 'undefined') return;
    document.removeEventListener('keydown', onKey);
    if (
      returnFocus instanceof HTMLElement &&
      returnFocus.isConnected &&
      !panel?.contains(returnFocus)
    ) {
      returnFocus.focus({ preventScroll: true });
    }
  });

  // On the body (a Portal): a modal opened from inside a container (the
  // composer's `@container` card is a containing block for fixed boxes)
  // still covers and dims the whole viewport (POP-20).
  return (
    <Portal>
      <div
        class={`modal-backdrop fixed inset-0 z-[60] flex p-4 ${
          props.animateSize ? 'flex-col items-center' : 'items-center justify-center'
        }`}
        data-testid={props.backdropTestId}
        onClick={event => {
          // A click inside a modal is not a click on what lies beneath it (the
          // page, or the modal this one was opened from).
          event.stopPropagation();
          if (event.target !== event.currentTarget || props.closeOnBackdrop === false) return;
          if (dismissible()) props.onClose();
        }}
      >
        <Show when={props.animateSize}>
          {/* Above the panel: half the free space while it opens, then its
              top, shrinking only when the panel would pass the bottom. */}
          <div
            ref={topSpacer}
            class="min-h-0"
            style={{ flex: pinnedTop() === undefined ? '1 1 0' : `0 1 ${pinnedTop()}px` }}
            aria-hidden="true"
          />
        </Show>
        <div
          ref={el => {
            panel = el;
            props.panelRef?.(el);
          }}
          role="dialog"
          aria-modal="true"
          aria-labelledby={props.ariaLabel ? undefined : titleId}
          aria-label={props.ariaLabel}
          tabindex="-1"
          class={`popup-surface flex max-h-[85vh] w-full flex-col overflow-hidden rounded-xl text-start font-manrope text-sm font-normal text-primary outline-none ${props.animateSize ? 'shrink-0' : ''} ${WIDTH[props.size ?? 'md']} ${props.class ?? ''}`}
          data-testid={props.testId}
          onKeyDown={props.onKeyDown}
          {...props.panelAttrs}
        >
          <header class="flex min-h-[52px] flex-none items-center gap-3 border-b border-bdr px-5 py-2.5">
            {headerStart()}
            <div class="min-w-0 flex-1">
              <h2
                id={titleId}
                class="truncate font-manrope text-base font-semibold leading-6 text-heading"
              >
                {props.title}
              </h2>
              <Show when={subtitle()}>
                <p class="truncate text-xs text-secondary">{subtitle()}</p>
              </Show>
            </div>
            <Show when={headerActions()}>
              <div class="flex flex-none items-center gap-2">{headerActions()}</div>
            </Show>
            <button
              type="button"
              class={`${barIconButtonClass()} -me-1.5`}
              aria-label={props.closeLabel ?? closeLabel()}
              title={format(t`Close (Esc)`)}
              data-testid={props.closeTestId}
              disabled={!dismissible()}
              onClick={() => props.onClose()}
            >
              <svg
                class="h-4 w-4"
                fill="none"
                stroke="currentColor"
                viewBox="0 0 24 24"
                aria-hidden="true"
              >
                <path
                  stroke-linecap="round"
                  stroke-linejoin="round"
                  stroke-width="2"
                  d="M6 18L18 6M6 6l12 12"
                />
              </svg>
            </button>
          </header>
          <div ref={body} class={`popup-scroll flex-1 ${props.bodyClass ?? 'px-5 py-4'}`}>
            <Show when={props.animateSize} fallback={props.children}>
              <div ref={content}>{props.children}</div>
            </Show>
          </div>
          <Show when={footer() || footerStart()}>
            <footer class="flex flex-none items-center justify-end gap-2 border-t border-bdr px-5 py-3">
              <Show when={footerStart()}>
                <div class="me-auto min-w-0 text-xs text-muted">{footerStart()}</div>
              </Show>
              {footer()}
            </footer>
          </Show>
        </div>
        <Show when={props.animateSize}>
          <div class="min-h-0 flex-[1_1_0]" aria-hidden="true" />
        </Show>
        {props.after}
      </div>
    </Portal>
  );
}

export default Modal;
