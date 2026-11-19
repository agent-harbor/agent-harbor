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

import {
  Index,
  Show,
  createEffect,
  createSignal,
  onCleanup,
  onMount,
  untrack,
  type JSX,
} from 'solid-js';

import type { BreakdownRow, ContextBreakdownView } from '../../viewmodel/context-breakdown-vm.js';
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
  /**
   * The endpoint's rows of the context popup (`context-breakdown-vm`): files with their line
   * ranges, parts, largest results and cache; `null` shows none.
   */
  contextBreakdown?: ContextBreakdownView | null | undefined;
  /** The context popup opened: the page asks the breakdown endpoint (and only then). */
  onContextOpen?: (() => void) | undefined;
  /** Refresh was pressed: the page asks the breakdown endpoint again. */
  onContextRefresh?: (() => void) | undefined;
  /** One second passed while a time left counts down: the page re-renders the rows. It asks nothing. */
  onContextTick?: (() => void) | undefined;
  /** The **Show real cost** checkbox changed. */
  onShowRealCostChange: (value: boolean) => void;
  /** Words for a refused write of the choice. */
  preferenceError?: string | null | undefined;
  /**
   * Draw only the spend chips (cost and rate, which open the cost popup) or
   * only the context chip, where a page splits them (the instructions card's
   * bottom row: the spend at its left, the context at its right). Absent: all.
   */
  only?: 'spend' | 'context';
  /**
   * More of the cost popup, after its figures: the instructions card puts the
   * choice of agents there (the operator, 2026-11-19: "The choice of agents is
   * nested inside the popup menu for the money spend"). With it, a spend chip
   * shows even before the session has a usage source (`$ —`).
   */
  costPopupExtra?: JSX.Element;
  /**
   * One rounded chip of segments (the instructions card's centre group, the
   * operator 2026-11-19: "[model | $spent ◔]"): `leading` (the model's
   * button), then the spend and its rate apart, as the TUI's session viewer
   * shows them (`$12.34` and `$4.20/h`), and the context as a small pie whose
   * figure is its tooltip. Absent: separate chips.
   */
  grouped?: { leading?: JSX.Element };
  /** A popup open from the start (a story's). */
  initialOpen?: 'cost' | 'context';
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
function popupPosition(anchor: HTMLElement): PopupPosition {
  const rect = anchor.getBoundingClientRect();
  const viewport = typeof window === 'undefined' ? POPUP_WIDTH_PX : window.innerWidth;
  const viewportHeight = typeof window === 'undefined' ? 0 : window.innerHeight;
  const width = Math.min(POPUP_WIDTH_PX, Math.max(0, viewport - 2 * EDGE_GAP_PX));
  const left = Math.min(Math.max(rect.left, EDGE_GAP_PX), viewport - width - EDGE_GAP_PX);
  // A chip in the bottom half (the page status bar) opens its popup upward.
  if (viewportHeight > 0 && rect.top > viewportHeight / 2) {
    return { bottom: viewportHeight - rect.top + 4, left, width };
  }
  return { top: rect.bottom + 4, left, width };
}

type PopupPosition = { top?: number; bottom?: number; left: number; width: number };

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
            <dt class="min-w-0 truncate text-secondary" title={row().title}>
              {row().label}
            </dt>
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

/** A list of breakdown rows: the label may be long (a path), so it wraps rather than truncates. */
function BreakdownRows(props: { rows: BreakdownRow[]; testId: string }) {
  return (
    <dl class="grid grid-cols-[1fr_auto] gap-x-3 gap-y-0.5" data-testid={props.testId}>
      <Index each={props.rows}>
        {row => (
          <>
            <dt class="min-w-0 break-all text-secondary" classList={{ 'pl-3': row().indent }}>
              {row().label}
            </dt>
            <dd class="text-right font-mono text-heading">{row().value}</dd>
          </>
        )}
      </Index>
    </dl>
  );
}

function BreakdownHeading(props: { children: string }) {
  return (
    <h3 class="mt-2 text-[11px] font-semibold uppercase tracking-wide text-muted">
      {props.children}
    </h3>
  );
}

/**
 * The endpoint's rows (SVSB § Context breakdown): `counting...` while the usage rows are
 * already drawn, then the files with their line ranges first, the parts, the largest results
 * and the cache; each refusal in words in place of the rows. Refresh asks again.
 */
function BreakdownBody(props: {
  view: ContextBreakdownView;
  onRefresh?: (() => void) | undefined;
}) {
  return (
    <div data-testid="context-breakdown" data-status={props.view.status}>
      <BreakdownHeading>Files in context</BreakdownHeading>
      <Show when={props.view.loadingNote}>
        <p class="text-muted" role="status" data-testid="context-breakdown-loading">
          {props.view.loadingNote}
        </p>
      </Show>
      <Show when={props.view.errorWords}>
        <p class="text-status-error" role="alert" data-testid="context-breakdown-error">
          {props.view.errorWords}
        </p>
      </Show>
      <Show when={props.view.staleNote}>
        <p class="text-muted" role="status" data-testid="context-breakdown-stale">
          {props.view.staleNote}
        </p>
      </Show>
      <Show when={props.view.status === 'ready'}>
        <Show
          when={props.view.files.length > 0}
          fallback={<p class="text-muted">{props.view.filesNote}</p>}
        >
          <BreakdownRows rows={props.view.files} testId="context-breakdown-files" />
        </Show>
        <Show when={props.view.filesOmitted}>
          {omitted => <BreakdownRows rows={[omitted()]} testId="context-breakdown-omitted" />}
        </Show>
        <BreakdownHeading>Prompt parts</BreakdownHeading>
        <BreakdownRows rows={props.view.parts} testId="context-breakdown-parts" />
        <Show when={props.view.largest.length > 0}>
          <BreakdownHeading>Largest results</BreakdownHeading>
          <BreakdownRows rows={props.view.largest} testId="context-breakdown-largest" />
        </Show>
        <BreakdownHeading>Cache</BreakdownHeading>
        <BreakdownRows rows={props.view.cache} testId="context-breakdown-cache" />
        <Show when={props.view.footnote}>
          <p class="mt-1 text-muted" data-testid="context-breakdown-footnote">
            {props.view.footnote}
          </p>
        </Show>
      </Show>
      <Show when={props.onRefresh && props.view.status !== 'idle'}>
        <button
          type="button"
          class="mt-2 rounded border border-bdr-subtle px-2 py-0.5 text-secondary hover:text-heading focus:outline-none focus:ring-1 focus:ring-brand-primary disabled:opacity-50"
          data-testid="context-breakdown-refresh"
          disabled={!props.view.canRefresh}
          onClick={() => props.onRefresh?.()}
        >
          Refresh
        </button>
      </Show>
    </div>
  );
}

function ContextPopupBody(props: {
  popup: ContextUsagePopup;
  breakdown?: ContextBreakdownView | null | undefined;
  onRefresh?: (() => void) | undefined;
}) {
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
          <dd
            class="text-right font-mono text-heading"
            title={props.popup.modelId ?? undefined}
            data-testid="context-popup-model"
          >
            {props.popup.model}
          </dd>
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
      {/* The endpoint's rows: below the usage rows, which never wait for them. */}
      <Show when={props.breakdown && props.breakdown.status !== 'idle' ? props.breakdown : null}>
        {view => <BreakdownBody view={view()} onRefresh={props.onRefresh} />}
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

/** The spend chip shown before a usage source exists, when the cost popup has more to offer. */
const NO_SPEND_CHIP: StatusChip = {
  id: 'cost',
  text: '$ —',
  ariaLabel: 'Session cost: none yet. Open the cost popup and the choice of agents',
};

/** The context chip's pie: the part used as an arc, the figure in its tooltip. */
function ContextPie(props: { fraction: number }) {
  const r = 5.5;
  const circumference = 2 * Math.PI * r;
  const tone = () =>
    props.fraction >= 0.9
      ? 'text-status-error'
      : props.fraction >= 0.7
        ? 'text-status-warning'
        : 'text-brand';
  return (
    <svg
      class={`h-3.5 w-3.5 -rotate-90 ${tone()}`}
      viewBox="0 0 14 14"
      aria-hidden="true"
      data-testid="context-pie"
      data-fraction={props.fraction.toFixed(2)}
    >
      <circle
        cx="7"
        cy="7"
        r={r}
        fill="none"
        stroke="currentColor"
        stroke-opacity="0.25"
        stroke-width="2"
      />
      <circle
        cx="7"
        cy="7"
        r={r}
        fill="none"
        stroke="currentColor"
        stroke-width="2"
        stroke-dasharray={`${(props.fraction * circumference).toFixed(2)} ${circumference.toFixed(2)}`}
      />
    </svg>
  );
}

const SEGMENT_CLASS =
  'inline-flex h-full items-center gap-1 px-2 text-xs text-secondary transition-colors hover:bg-surface-hover hover:text-heading focus:outline-none focus-visible:ring-1 focus-visible:ring-inset focus-visible:ring-brand-primary';

export function StatusRowChips(props: StatusRowChipsProps) {
  const id = `status-row-${++instanceCounter}`;
  const chips = (): StatusChip[] => {
    const shown = props.chips.filter(chip =>
      props.only === 'spend'
        ? POPUP_OF_CHIP[chip.id] === 'cost'
        : props.only === 'context'
          ? POPUP_OF_CHIP[chip.id] === 'context'
          : true,
    );
    const spend = props.only !== 'context';
    if (spend && props.costPopupExtra && !shown.some(chip => chip.id === 'cost')) {
      return [NO_SPEND_CHIP, ...shown];
    }
    return shown;
  };
  const popupId = (kind: PopupKind) => `${id}-${kind}-popup`;

  const [open, setOpen] = createSignal<{ kind: PopupKind; chip: StatusChipId } | null>(null);
  // A story's popup opens once its chip is in the document.
  let initialDone = false;
  onMount(() =>
    createEffect(() => {
      const initial = props.initialOpen;
      if (initialDone || !initial) return;
      const chip = chips().find(c => POPUP_OF_CHIP[c.id] === initial);
      if (!chip) return;
      initialDone = true;
      queueMicrotask(() => setOpen({ kind: initial, chip: chip.id }));
    }),
  );
  const [position, setPosition] = createSignal<PopupPosition>({
    top: 0,
    left: 0,
    width: POPUP_WIDTH_PX,
  });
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
    const content =
      current.kind === 'cost' ? (props.costPopup ?? props.costPopupExtra) : props.contextPopup;
    if (!content || chips().length === 0) setOpen(null);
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
      // A popup closed (or re-rendered) meanwhile is not focused.
      if (!popupRef?.isConnected) return;
      const first = popupRef.querySelector<HTMLElement>(FOCUSABLE);
      (first ?? popupRef).focus();
    });
    onCleanup(() => {
      document.removeEventListener('pointerdown', onPointerDown, true);
      document.removeEventListener('keydown', onKeyDown, true);
      window.removeEventListener('resize', place);
    });
  });

  // The context popup asks the breakdown endpoint when it opens, and at no other time.
  createEffect(() => {
    if (open()?.kind === 'context') untrack(() => props.onContextOpen?.());
  });

  // A time left counts down once a second while the popup shows one; this asks nothing.
  createEffect(() => {
    if (open()?.kind !== 'context' || !props.contextBreakdown?.ticking) return;
    const timer = setInterval(() => props.onContextTick?.(), 1000);
    onCleanup(() => clearInterval(timer));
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

  const items = () => (
    <Index each={chips()}>
      {chip => (
        <>
          <button
            type="button"
            ref={element => chipRefs.set(chip().id, element)}
            class={
              props.grouped
                ? // In the instructions card the rate gives up its room before
                  // the whole group does (a container query on the card).
                  chip().id === 'rate'
                  ? SEGMENT_CLASS.replace('inline-flex', 'hidden @min-[600px]:inline-flex')
                  : SEGMENT_CLASS
                : CHIP_CLASS
            }
            data-testid={`status-chip-${chip().id}`}
            aria-label={chip().ariaLabel}
            title={props.grouped && chip().id === 'context' ? chip().text : undefined}
            aria-haspopup="dialog"
            aria-expanded={open()?.chip === chip().id}
            aria-controls={
              open()?.chip === chip().id ? popupId(POPUP_OF_CHIP[chip().id]) : undefined
            }
            onClick={() => toggle(chip())}
          >
            <Show when={props.grouped && chip().id === 'context'} fallback={chip().text}>
              <ContextPie fraction={chip().fraction ?? 0} />
            </Show>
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
                class="popup-surface fixed z-50 max-h-[70vh] overflow-y-auto p-3 text-xs focus:outline-none"
                style={{
                  top: position().top !== undefined ? `${position().top}px` : undefined,
                  bottom: position().bottom !== undefined ? `${position().bottom}px` : undefined,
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
                <Show when={current.kind === 'cost' && props.costPopupExtra}>
                  <div
                    class={props.costPopup ? 'mt-3 border-t border-bdr-subtle pt-2' : ''}
                    data-testid="cost-popup-extra"
                  >
                    {props.costPopupExtra}
                  </div>
                </Show>
                <Show when={current.kind === 'context' && props.contextPopup}>
                  <ContextPopupBody
                    popup={props.contextPopup!}
                    breakdown={props.contextBreakdown}
                    onRefresh={props.onContextRefresh}
                  />
                </Show>
              </div>
            )}
          </Show>
        </>
      )}
    </Index>
  );
  return (
    <Show when={props.grouped} fallback={items()}>
      {grouped => (
        <div
          class="inline-flex h-6 min-w-0 flex-none items-stretch divide-x divide-bdr-subtle overflow-hidden rounded-full border border-bdr-subtle bg-surface-hover/60"
          data-testid="usage-chip-group"
        >
          <Show when={grouped().leading}>{grouped().leading}</Show>
          <div class="inline-flex items-stretch">{items()}</div>
        </div>
      )}
    </Show>
  );
}
