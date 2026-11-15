/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * StatusRowChips (WPAR-AREQ1 and WPAR-AREQ2 of specs/WebUI-PRD.md): the cost,
 * spending-rate and `N% ctx` chips of the task details page's info row, and the
 * popup each opens (SVSB-AREQ3 and SVSB-AREQ6 of
 * specs/Session-Viewer-Status-Bar.md, § Popups).
 *
 * A pure renderer of what `status-chips-vm` derived from the server's
 * `SessionUsageSummary`: it words no figure and holds no rule. The chips are the
 * info row's own flex items (they wrap with it and never overlap, TDP-AREQ9), in
 * the status row's order; the cost and the spending-rate chips open the same cost
 * popup. A popup is anchored under the chip that opened it, takes the focus,
 * keeps Tab inside, and closes on `Esc` (the focus returns to the chip) or a
 * click outside.
 *
 * Accessibility: a chip is a `button` with `aria-haspopup="dialog"` and
 * `aria-expanded`; a popup is a labelled `dialog`; **Show real cost** is a
 * native checkbox (Space toggles it); the sparkline is an `img` with a text
 * alternative.
 */

import { Index, Show, createEffect, createSignal, onCleanup } from 'solid-js';

import type {
  ContextUsagePopup,
  CostPopup,
  PopupRow,
  PopupSection,
  StatusChip,
  StatusChipId,
} from '../../viewmodel/status-chips-vm.js';

export interface StatusRowChipsProps {
  /** The chips to show, in the status row's order; none hides everything. */
  chips: StatusChip[];
  /** The cost popup's content; `null` when there is none to show. */
  costPopup: CostPopup | null;
  /** The context popup's usage rows; `null` when there is none to show. */
  contextPopup: ContextUsagePopup | null;
  /** The **Show real cost** checkbox changed. */
  onShowRealCostChange: (value: boolean) => void;
  /** Words for a refused write of the choice. */
  preferenceError?: string | null | undefined;
}

type PopupKind = 'cost' | 'context';

/** What a chip opens: the cost and the rate chips open the cost popup. */
const POPUP_OF_CHIP: Record<StatusChipId, PopupKind> = {
  cost: 'cost',
  rate: 'cost',
  context: 'context',
};

const CHIP_CLASS =
  'inline-flex min-w-0 flex-shrink-0 items-center gap-1 rounded-full border border-bdr-subtle bg-surface-hover px-2 py-0.5 text-xs text-secondary transition-colors hover:border-brand-primary/50 hover:text-heading focus:outline-none focus:ring-1 focus:ring-brand-primary';

/** The popup's width, and the gap kept to the viewport's edge. */
const POPUP_WIDTH_PX = 352;
const EDGE_GAP_PX = 8;

const FOCUSABLE =
  'a[href], button:not([disabled]), input:not([disabled]), select:not([disabled]), textarea:not([disabled]), [tabindex]:not([tabindex="-1"])';

/** Where a popup sits: under its chip, kept inside the viewport. */
function popupPosition(anchor: HTMLElement): { top: number; left: number; width: number } {
  const rect = anchor.getBoundingClientRect();
  const viewport = typeof window === 'undefined' ? POPUP_WIDTH_PX : window.innerWidth;
  const width = Math.min(POPUP_WIDTH_PX, Math.max(0, viewport - 2 * EDGE_GAP_PX));
  const left = Math.min(Math.max(rect.left, EDGE_GAP_PX), viewport - width - EDGE_GAP_PX);
  return { top: rect.bottom + 4, left, width };
}

/** The sparkline's polyline points in a `width` x `height` box; a flat history is a flat line. */
export function sparklinePoints(history: readonly number[], width: number, height: number): string {
  if (history.length === 0) return '';
  const top = Math.max(...history, 0);
  const step = history.length > 1 ? width / (history.length - 1) : 0;
  return history
    .map((value, index) => {
      const x = history.length > 1 ? index * step : width / 2;
      const y = top > 0 ? height - (value / top) * height : height;
      return `${x.toFixed(1)},${y.toFixed(1)}`;
    })
    .join(' ');
}

function Rows(props: { rows: PopupRow[]; testId?: string }) {
  return (
    <dl class="grid grid-cols-[1fr_auto] gap-x-3 gap-y-0.5" data-testid={props.testId}>
      <Index each={props.rows}>
        {row => (
          <>
            <dt class="min-w-0 truncate text-secondary">{row().label}</dt>
            <dd class="text-right font-mono text-heading">{row().value}</dd>
          </>
        )}
      </Index>
    </dl>
  );
}

function Section(props: { section: PopupSection; testId: string }) {
  return (
    <section data-testid={props.testId}>
      <h3 class="mt-2 text-[11px] font-semibold uppercase tracking-wide text-muted">
        {props.section.heading}
      </h3>
      <Show
        when={props.section.rows.length > 0}
        fallback={<p class="text-muted">{props.section.emptyNote ?? 'None'}</p>}
      >
        <Rows rows={props.section.rows} />
      </Show>
    </section>
  );
}

function CostPopupBody(props: {
  popup: CostPopup;
  onShowRealCostChange: (value: boolean) => void;
  preferenceError?: string | null | undefined;
}) {
  return (
    <>
      {/* The checkbox is the popup's first row, so it stays reachable on a short screen. */}
      <label class="flex items-center gap-2 text-heading">
        <input
          type="checkbox"
          data-testid="show-real-cost-checkbox"
          checked={props.popup.showRealCost}
          onChange={event => props.onShowRealCostChange(event.currentTarget.checked)}
        />
        <span>Show real cost</span>
      </label>
      <Show when={props.preferenceError}>
        <p role="alert" class="text-status-error" data-testid="show-real-cost-error">
          {props.preferenceError}
        </p>
      </Show>

      <Index each={props.popup.figures}>
        {figure => (
          <div class="mt-2" data-testid={`cost-popup-figure-${figure().figure}`}>
            <div class="flex items-baseline justify-between gap-3">
              <span class="text-secondary">{figure().name}</span>
              <span class="font-mono text-heading">{figure().text}</span>
            </div>
            <Index each={figure().basis}>{line => <p class="pl-3 text-muted">{line()}</p>}</Index>
          </div>
        )}
      </Index>

      <Show when={props.popup.lineage}>
        {lineage => (
          <div class="mt-2" data-testid="cost-popup-lineage">
            <Rows rows={[lineage()]} />
            <Show when={props.popup.lineageNote}>
              <p class="pl-3 text-muted">{props.popup.lineageNote}</p>
            </Show>
          </div>
        )}
      </Show>

      <section class="mt-2" data-testid="cost-popup-rate">
        <h3 class="text-[11px] font-semibold uppercase tracking-wide text-muted">
          {props.popup.rate.heading}
        </h3>
        <Rows rows={props.popup.rate.rows} />
        <svg
          role="img"
          aria-label={`Spending rate of each minute of the session, ${props.popup.rate.history.length} minute${props.popup.rate.history.length === 1 ? '' : 's'}`}
          data-testid="cost-popup-sparkline"
          data-bucket-count={props.popup.rate.history.length}
          viewBox="0 0 200 24"
          class="mt-1 h-6 w-full text-brand-primary"
          preserveAspectRatio="none"
        >
          <polyline
            fill="none"
            stroke="currentColor"
            stroke-width="1.5"
            points={sparklinePoints(props.popup.rate.history, 200, 22)}
            transform="translate(0 1)"
          />
        </svg>
      </section>

      <Index each={props.popup.breakdowns}>
        {(section, index) => (
          <Section section={section()} testId={`cost-popup-breakdown-${index}`} />
        )}
      </Index>

      <Show when={props.popup.notes.length > 0}>
        <div class="mt-2 text-muted" data-testid="cost-popup-notes">
          <Index each={props.popup.notes}>{note => <p>{note()}</p>}</Index>
        </div>
      </Show>
    </>
  );
}

function ContextPopupBody(props: { popup: ContextUsagePopup }) {
  return (
    <>
      <Show
        when={props.popup.occupancy}
        fallback={<p class="text-muted">No main-conversation request yet</p>}
      >
        <dl class="grid grid-cols-[1fr_auto] gap-x-3 gap-y-0.5" data-testid="context-popup-usage">
          <dt class="text-secondary">Occupancy</dt>
          <dd class="text-right font-mono text-heading" data-testid="context-popup-occupancy">
            {props.popup.occupancy}
          </dd>
          <dt class="text-secondary">Model</dt>
          <dd class="text-right font-mono text-heading">{props.popup.model}</dd>
          <Index each={props.popup.tokens}>
            {row => (
              <>
                <dt class="text-secondary">{row().label}</dt>
                <dd class="text-right font-mono text-heading">{row().value}</dd>
              </>
            )}
          </Index>
        </dl>
      </Show>
      <section data-testid="context-popup-compactions">
        <h3 class="mt-2 text-[11px] font-semibold uppercase tracking-wide text-muted">
          Compactions
        </h3>
        <Show when={props.popup.compactions.length > 0} fallback={<p class="text-muted">None</p>}>
          <Rows rows={props.popup.compactions} />
        </Show>
      </section>
      <Show when={props.popup.notes.length > 0}>
        <div class="mt-2 text-muted" data-testid="context-popup-notes">
          <Index each={props.popup.notes}>{note => <p>{note()}</p>}</Index>
        </div>
      </Show>
    </>
  );
}

let instanceCounter = 0;

export function StatusRowChips(props: StatusRowChipsProps) {
  const id = `status-row-${++instanceCounter}`;
  const popupId = (kind: PopupKind) => `${id}-${kind}-popup`;

  const [open, setOpen] = createSignal<{ kind: PopupKind; chip: StatusChipId } | null>(null);
  const [position, setPosition] = createSignal({ top: 0, left: 0, width: POPUP_WIDTH_PX });
  const chipRefs = new Map<StatusChipId, HTMLButtonElement>();
  let popupRef: HTMLDivElement | undefined;

  const anchor = () => {
    const current = open();
    return current ? chipRefs.get(current.chip) : undefined;
  };

  const close = (returnFocus: boolean) => {
    const chip = anchor();
    setOpen(null);
    if (returnFocus) chip?.focus();
  };

  // A popup whose content went away (the usage source left) closes with it.
  createEffect(() => {
    const current = open();
    if (!current) return;
    const content = current.kind === 'cost' ? props.costPopup : props.contextPopup;
    if (!content || props.chips.length === 0) setOpen(null);
  });

  // While a popup is open: it takes the focus, Esc and an outside click close it, and the
  // viewport's changes move it with its chip.
  createEffect(() => {
    if (!open() || typeof document === 'undefined') return;
    const place = () => {
      const chip = anchor();
      if (chip) setPosition(popupPosition(chip));
    };
    place();
    const onPointerDown = (event: PointerEvent) => {
      const target = event.target as Node | null;
      if (target && (popupRef?.contains(target) || anchor()?.contains(target))) return;
      close(false);
    };
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === 'Escape') {
        event.preventDefault();
        event.stopPropagation();
        close(true);
      }
    };
    document.addEventListener('pointerdown', onPointerDown, true);
    document.addEventListener('keydown', onKeyDown, true);
    window.addEventListener('resize', place);
    // The popup is in the document once this effect has run; focus its first control.
    queueMicrotask(() => {
      const first = popupRef?.querySelector<HTMLElement>(FOCUSABLE);
      (first ?? popupRef)?.focus();
    });
    onCleanup(() => {
      document.removeEventListener('pointerdown', onPointerDown, true);
      document.removeEventListener('keydown', onKeyDown, true);
      window.removeEventListener('resize', place);
    });
  });

  // Tab and Shift+Tab stay inside the popup.
  const trapTab = (event: KeyboardEvent) => {
    if (event.key !== 'Tab' || !popupRef) return;
    const focusable = [...popupRef.querySelectorAll<HTMLElement>(FOCUSABLE)];
    if (focusable.length === 0) {
      event.preventDefault();
      popupRef.focus();
      return;
    }
    const first = focusable[0]!;
    const last = focusable[focusable.length - 1]!;
    const active = document.activeElement;
    if (event.shiftKey && (active === first || active === popupRef)) {
      event.preventDefault();
      last.focus();
    } else if (!event.shiftKey && active === last) {
      event.preventDefault();
      first.focus();
    }
  };

  const toggle = (chip: StatusChip) => {
    const current = open();
    if (current?.chip === chip.id) {
      close(true);
      return;
    }
    setOpen({ kind: POPUP_OF_CHIP[chip.id], chip: chip.id });
  };

  return (
    <Index each={props.chips}>
      {chip => (
        <>
          <button
            type="button"
            ref={element => chipRefs.set(chip().id, element)}
            class={CHIP_CLASS}
            data-testid={`status-chip-${chip().id}`}
            aria-label={chip().ariaLabel}
            aria-haspopup="dialog"
            aria-expanded={open()?.chip === chip().id}
            aria-controls={
              open()?.chip === chip().id ? popupId(POPUP_OF_CHIP[chip().id]) : undefined
            }
            onClick={() => toggle(chip())}
          >
            {chip().text}
          </button>
          <Show when={open()?.chip === chip().id ? open() : null} keyed>
            {current => (
              <div
                ref={element => (popupRef = element)}
                id={popupId(current.kind)}
                role="dialog"
                aria-modal="true"
                aria-label={current.kind === 'cost' ? 'Session cost' : 'Context usage'}
                tabindex="-1"
                data-testid={`${current.kind}-popup`}
                class="fixed z-50 max-h-[70vh] overflow-y-auto rounded-lg border border-bdr bg-surface-overlay p-3 text-xs shadow-2xl focus:outline-none"
                style={{
                  top: `${position().top}px`,
                  left: `${position().left}px`,
                  width: `${position().width}px`,
                }}
                onKeyDown={trapTab}
              >
                {/* Not keyed: a new frame updates the rows in place, so the focus and the
                    scroll position of an open popup survive it. */}
                <Show when={current.kind === 'cost' && props.costPopup}>
                  <CostPopupBody
                    popup={props.costPopup!}
                    onShowRealCostChange={props.onShowRealCostChange}
                    preferenceError={props.preferenceError}
                  />
                </Show>
                <Show when={current.kind === 'context' && props.contextPopup}>
                  <ContextPopupBody popup={props.contextPopup!} />
                </Show>
              </div>
            )}
          </Show>
        </>
      )}
    </Index>
  );
}
