/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Shared Task Details layout shell.
 *
 * The Storybook Task Details designs are the canonical visual target for this
 * page. This shell keeps the live route and Storybook stories on the same
 * three-column layout contract while letting each host provide its own data
 * sources for the task list, activity timeline, and file diff panels.
 */

import {
  Show,
  createEffect,
  createSignal,
  on,
  onCleanup,
  onMount,
  untrack,
  type JSX,
} from 'solid-js';

import type { TaskDetailsLayoutVM } from '../../viewmodel/task-details-layout-vm.js';
import { trackScrollbarActivity } from '../../lib/scrollbar-activity.js';
import {
  CENTER_MIN_WIDTH_PX,
  RESIZE_HANDLE_PX,
  SIDEBAR_MIN_WIDTH_PX,
  sidebarPresentation,
} from '../../lib/shell-layout.js';
import { barIconButtonClass } from './bar-icon-button.js';
import { RightSidebarSlot } from './RightSidebarSlot.js';

export interface TaskDetailsShellProps {
  layout: TaskDetailsLayoutVM;
  taskList: JSX.Element;
  center: JSX.Element;
  files: JSX.Element;
  class?: string;
  testId?: string;
  /**
   * Show the task-list column at every width (the fixed mode only). By default
   * it shows from the `lg` breakpoint up. The resizable mode shows a sidebar
   * whenever its toggle is on, at every width (see `onSidebarHide`).
   */
  taskListAlwaysVisible?: boolean;
  /**
   * Show the files sidebar at every width (the fixed mode only). By default it
   * shows from the `xl` breakpoint up, so that a phone keeps the centre column.
   */
  filesAlwaysVisible?: boolean;
  /**
   * Resizable sidebars (the operator's design, 2026-11-18): drag handles
   * between the columns, and either sidebar can be widened to the full
   * width, with a fast animation; each sidebar is a CSS container, so its
   * content reflows into columns of cards as it grows. Absent: the fixed
   * widths above.
   */
  resizable?: boolean;
  /** The sidebar shown at the full width, when one is (`resizable` only). */
  expanded?: 'left' | 'right' | null;
  /** Called when a handle's double-click or Escape changes `expanded`. */
  onExpandedChange?: (side: 'left' | 'right' | null) => void;
  /**
   * Hides a sidebar, when the resizable shell closes one itself
   * (shell-layout.ts, WUI-SH-12): narrower than both sidebars and the centre
   * need, opening one sidebar hides the other; an overlay's close button or
   * Escape hides it; and the window narrowing into the overlay width hides
   * the sidebars that were beside the centre. Each is `'layout'`: the width,
   * not the user, closed it, so the page hides it without changing the
   * user's saved choice (`createShownSidebars`), which comes back with
   * `onSidebarsFit`.
   */
  onSidebarHide?: (side: 'left' | 'right', cause: 'layout') => void;
  /**
   * The window widened back to where both sidebars fit beside the centre:
   * the sidebars the width hid show again as the user left them.
   */
  onSidebarsFit?: () => void;
  /**
   * The task page's rule for its right sidebar (TDP-18 and the 900 px row of
   * task-details.md § 3.1; `resizable` only): where an even split would leave
   * the centre under its minimum, the page opens with the right sidebar
   * hidden for the width, and opened, it takes what the centre leaves above
   * its minimum, overlaying the centre where that is under the sidebar's own
   * minimum. Without it the shell narrows the sidebars to fit (WUI-SH-12).
   */
  rightYieldsToCentre?: boolean;
  /** Each sidebar's name as a full-screen overlay (its dialog's name and title). */
  sidebarLabels?: { left?: string; right?: string };
}

export interface TaskDetailsSidebarToggleButtonProps {
  side: 'left' | 'right';
  /** Whether the sidebar shows (`aria-pressed`). */
  active: boolean;
  /** Toggles the sidebar's visibility. */
  onClick: () => void;
  label?: string;
  class?: string;
  /** Whether the sidebar is maximized (the shell's `expanded` side). */
  maximized?: boolean;
  /**
   * Whether the OTHER sidebar is maximized, hiding this one and the centre.
   * Toggling this sidebar then leaves that full screen: the other sidebar
   * returns to its normal width and this one shows beside it (the operator,
   * 2026-11-19).
   */
  otherMaximized?: boolean;
  /**
   * Maximizes (`true`) or restores (`false`) the sidebar; restoring also
   * leaves the other sidebar's full screen. Given, the button takes the
   * operator's click semantics (2026-11-19), see {@link sidebarToggleAction}:
   * at the normal width a single click toggles the sidebar and a double click
   * (or Shift+Enter / Shift+Space) maximizes it, showing it first; maximized,
   * a single click restores its normal width and a double click hides it
   * completely. A single click then waits {@link SIDEBAR_TOGGLE_DOUBLE_CLICK_MS}
   * for a second one.
   */
  onMaximizedChange?: (maximized: boolean) => void;
  /**
   * The page has no such sidebar: the toggle is still drawn, at its place, in
   * the bar buttons' disabled style, with this tooltip (TOP-66: "When a
   * particular page doesn't have a right sidebar, we can gray its button out").
   */
  disabledReason?: string;
}

/** The tooltip of a right toggle on a page with no side panel (TOP-66). */
export const NO_SIDE_PANEL_REASON = 'This page has no side panel';

/** How long a sidebar toggle's single click waits for a second click (a double click). */
export const SIDEBAR_TOGGLE_DOUBLE_CLICK_MS = 220;

/** A sidebar's state, as its toggle sees it. */
export type SidebarToggleState = 'hidden' | 'normal' | 'maximized' | 'other-maximized';

/** What a toggle's gesture does to its sidebar. */
export type SidebarToggleAction = 'show' | 'hide' | 'maximize' | 'restore' | 'hide-from-maximized';

/**
 * The operator's toggle semantics (2026-11-19): "a single click while the
 * sidebar is shown full screen should bring it back to its normal state,
 * while a double click should hide it completely"; at the normal width a
 * single click toggles and a double click maximizes; and "if one of the
 * sidebars is in full screen, toggling the other should also break the full
 * screen and bring back the first one to a normal expanded state".
 */
export function sidebarToggleAction(
  state: SidebarToggleState,
  gesture: 'single' | 'double',
): SidebarToggleAction {
  if (state === 'maximized') return gesture === 'single' ? 'restore' : 'hide-from-maximized';
  if (gesture === 'double') return 'maximize';
  if (state === 'normal') return 'hide';
  // Hidden, or hidden behind the other sidebar's full screen: show it (which
  // leaves that full screen).
  return 'show';
}

/** Whether a key event is the toggle's keyboard double click (Shift+Enter or Shift+Space). */
const isMaximizeKey = (e: KeyboardEvent) =>
  e.shiftKey && !e.altKey && !e.ctrlKey && !e.metaKey && (e.key === 'Enter' || e.key === ' ');

export function TaskDetailsSidebarToggleButton(
  props: TaskDetailsSidebarToggleButtonProps,
): JSX.Element {
  const baseLabel = () =>
    props.label ?? (props.side === 'left' ? 'Toggle task list' : 'Toggle files panel');
  const state = (): SidebarToggleState =>
    props.maximized
      ? 'maximized'
      : props.otherMaximized
        ? 'other-maximized'
        : props.active
          ? 'normal'
          : 'hidden';
  const label = () => {
    if (props.disabledReason) return props.disabledReason;
    if (!props.onMaximizedChange) return baseLabel();
    return state() === 'maximized'
      ? `${baseLabel()}: click to restore the normal width, double-click or Shift+Enter to hide`
      : `${baseLabel()} (double-click or Shift+Enter to maximize)`;
  };
  const guideX = () => (props.side === 'left' ? '9' : '15');

  // The single click, deferred until a double click can no longer follow it.
  let pending: ReturnType<typeof setTimeout> | undefined;
  // The sidebar's state when the click (or double click) began: a double click
  // acts on the state its first click saw, so a slow double click, whose first
  // click has already run, still lands where it should.
  let stateAtFirstClick: SidebarToggleState | undefined;
  const cancelPending = () => {
    if (pending !== undefined) clearTimeout(pending);
    pending = undefined;
  };
  onCleanup(cancelPending);

  const apply = (action: SidebarToggleAction) => {
    switch (action) {
      case 'show':
        if (props.otherMaximized) props.onMaximizedChange?.(false);
        if (!props.active) props.onClick();
        break;
      case 'hide':
        props.onClick();
        break;
      case 'maximize':
        if (!props.active) props.onClick();
        props.onMaximizedChange?.(true);
        break;
      case 'restore':
        props.onMaximizedChange?.(false);
        if (!props.active) props.onClick();
        break;
      case 'hide-from-maximized':
        props.onMaximizedChange?.(false);
        if (props.active) props.onClick();
        break;
    }
  };

  const onClick = (e: MouseEvent) => {
    if (!props.onMaximizedChange) {
      props.onClick();
      return;
    }
    // The second click of a double click: the dblclick event acts.
    if (e.detail >= 2) return;
    stateAtFirstClick = state();
    cancelPending();
    // A keyboard activation (Enter, Space) has no double click to wait for.
    if (e.detail === 0) {
      stateAtFirstClick = undefined;
      apply(sidebarToggleAction(state(), 'single'));
      return;
    }
    pending = setTimeout(() => {
      pending = undefined;
      apply(sidebarToggleAction(state(), 'single'));
    }, SIDEBAR_TOGGLE_DOUBLE_CLICK_MS);
  };
  const onDblClick = () => {
    if (!props.onMaximizedChange) return;
    cancelPending();
    const was = stateAtFirstClick ?? state();
    stateAtFirstClick = undefined;
    apply(sidebarToggleAction(was, 'double'));
  };
  const onKeyDown = (e: KeyboardEvent) => {
    if (!props.onMaximizedChange || !isMaximizeKey(e)) return;
    // Prevented, the key does not also activate the button (a click).
    e.preventDefault();
    if (e.repeat) return;
    cancelPending();
    apply(sidebarToggleAction(state(), 'double'));
  };
  const onKeyUp = (e: KeyboardEvent) => {
    // Space activates a button on its release.
    if (props.onMaximizedChange && isMaximizeKey(e)) e.preventDefault();
  };

  // `touch-manipulation`: a double tap on a touch screen is the button's
  // double click (maximize), never the browser's double-tap zoom.
  return (
    <button
      type="button"
      onClick={onClick}
      onDblClick={onDblClick}
      onKeyDown={onKeyDown}
      onKeyUp={onKeyUp}
      class={`
        ${barIconButtonClass({ on: props.active && !props.disabledReason })} ${props.disabledReason ? '' : 'cursor-pointer'} touch-manipulation select-none
        ${props.class ?? ''}
      `}
      disabled={props.disabledReason !== undefined}
      title={label()}
      aria-label={label()}
      aria-pressed={props.active && !props.otherMaximized && !props.disabledReason}
      aria-keyshortcuts={props.onMaximizedChange ? 'Shift+Enter Shift+Space' : undefined}
      data-maximized={props.maximized ? '' : undefined}
      data-testid={`task-details-${props.side}-sidebar-toggle`}
    >
      <svg class="h-4 w-4" fill="none" stroke="currentColor" viewBox="0 0 24 24" aria-hidden="true">
        <rect x="3" y="3" width="18" height="18" rx="2" stroke-width="1.5" />
        <line x1={guideX()} y1="3" x2={guideX()} y2="21" stroke-width="1.5" />
      </svg>
    </button>
  );
}

export function TaskDetailsShell(props: TaskDetailsShellProps): JSX.Element {
  return (
    <Show when={props.resizable} fallback={<FixedShell {...props} />}>
      <ResizableShell {...props} />
    </Show>
  );
}

const MIN_SIDEBAR = SIDEBAR_MIN_WIDTH_PX;
const HANDLE_PX = RESIZE_HANDLE_PX;
const MIN_CENTER = CENTER_MIN_WIDTH_PX;

/** The overlay's default names (`sidebarLabels`). */
const OVERLAY_LABELS = { left: 'Conversations and branches', right: 'Side panel' } as const;

/** The focusable elements inside `root`, in tab order (the overlay's focus trap). */
function tabbables(root: HTMLElement): HTMLElement[] {
  return Array.from(
    root.querySelectorAll<HTMLElement>(
      'a[href], button:not([disabled]), input:not([disabled]), select:not([disabled]), textarea:not([disabled]), [tabindex]:not([tabindex="-1"])',
    ),
  ).filter(el => el.tabIndex >= 0 && !el.closest('[inert]') && el.getClientRects().length > 0);
}

/** A full-screen sidebar's top row: its name and its close button. */
function OverlayBar(props: { label: string; onClose: () => void; side: 'left' | 'right' }) {
  return (
    <div class="flex h-9 flex-none items-center justify-between gap-2 border-b border-bdr px-inset-panel">
      <h2 class="truncate text-xs font-medium text-secondary">{props.label}</h2>
      <button
        type="button"
        class={`${barIconButtonClass()} cursor-pointer`}
        aria-label={`Close the ${props.label.toLowerCase()}`}
        title="Close (Esc)"
        aria-keyshortcuts="Escape"
        data-testid={`task-details-${props.side}-overlay-close`}
        onClick={() => props.onClose()}
      >
        <svg
          class="h-4 w-4"
          fill="none"
          stroke="currentColor"
          viewBox="0 0 24 24"
          aria-hidden="true"
        >
          <path stroke-linecap="round" stroke-width="1.75" d="M6 6l12 12M18 6L6 18" />
        </svg>
      </button>
    </div>
  );
}

/**
 * The widths the two sidebars get in a shell `width` px wide: what the viewer
 * dragged them to, narrowed (the right one first, then the left, never below
 * {@link MIN_SIDEBAR}) so that the centre keeps {@link MIN_CENTER} px beside
 * them and their resize handles (LSB-40, WUI-SH-5: at 900 the centre is 360). A
 * sidebar the viewer turned on therefore always shows, whatever the window's
 * breakpoint (the operator, 2026-11-18: "The button for toggling the right
 * sidebar also still doesn't work" — below the `xl` breakpoint it used to be
 * hidden by CSS whatever the toggle said).
 */
export function fitSidebarWidths(input: {
  width: number;
  left: number;
  right: number;
  leftVisible: boolean;
  rightVisible: boolean;
}): { left: number; right: number } {
  let left = input.leftVisible ? input.left : 0;
  let right = input.rightVisible ? input.right : 0;
  // Each visible sidebar's resize handle takes its width too.
  const handles = HANDLE_PX * (Number(input.leftVisible) + Number(input.rightVisible));
  let excess = left + right + handles + MIN_CENTER - input.width;
  if (excess > 0 && input.rightVisible) {
    const give = Math.min(excess, Math.max(0, right - MIN_SIDEBAR));
    right -= give;
    excess -= give;
  }
  if (excess > 0 && input.leftVisible) {
    const give = Math.min(excess, Math.max(0, left - MIN_SIDEBAR));
    left -= give;
  }
  return { left, right };
}

/** How far past the centre's minimum a drag must go to widen a sidebar to the full width. */
export const FULL_WIDTH_OVERSHOOT = 80;

/** How far an arrow key moves a handle. */
export const RESIZE_KEY_STEP = 24;

/** Whether `el` takes typed text, where Escape belongs to the field. */
const isEditable = (el: EventTarget | null) =>
  el instanceof HTMLElement &&
  (el.isContentEditable || ['INPUT', 'TEXTAREA', 'SELECT'].includes(el.tagName));

/**
 * A drag handle between two columns; double-click widens its sidebar to the
 * full width. It is a focusable separator too: ArrowLeft and ArrowRight move
 * it by {@link RESIZE_KEY_STEP} pixels, Enter toggles the full width.
 */
function ResizeHandle(props: {
  side: 'left' | 'right';
  /** The sidebar's width and its bounds, for assistive technology. */
  value: number;
  min: number;
  max: number;
  onDrag: (dx: number) => void;
  onDragEnd: () => void;
  onToggleFull: () => void;
}): JSX.Element {
  let stop: (() => void) | undefined;
  onCleanup(() => stop?.());
  const start = (e: PointerEvent & { currentTarget: HTMLDivElement }) => {
    if (e.button !== 0) return;
    e.preventDefault();
    stop?.();
    const handle = e.currentTarget;
    const pointerId = e.pointerId;
    // Captured, the handle keeps the pointer's events while it is over an
    // iframe or off the window, and a lost capture ends the drag.
    let captured = false;
    try {
      handle.setPointerCapture(pointerId);
      captured = handle.hasPointerCapture(pointerId);
    } catch {
      captured = false;
    }
    const target: HTMLElement | Window = captured ? handle : window;
    let last = e.clientX;
    const move = (ev: Event) => {
      const pe = ev as PointerEvent;
      if (pe.pointerId !== pointerId) return;
      props.onDrag(pe.clientX - last);
      last = pe.clientX;
    };
    const end = () => {
      if (stop !== end) return;
      stop = undefined;
      target.removeEventListener('pointermove', move);
      target.removeEventListener('pointerup', end);
      target.removeEventListener('pointercancel', end);
      handle.removeEventListener('lostpointercapture', end);
      try {
        if (handle.hasPointerCapture?.(pointerId)) handle.releasePointerCapture(pointerId);
      } catch {
        // already released
      }
      props.onDragEnd();
    };
    stop = end;
    target.addEventListener('pointermove', move);
    target.addEventListener('pointerup', end);
    target.addEventListener('pointercancel', end);
    handle.addEventListener('lostpointercapture', end);
  };
  const onKeyDown = (e: KeyboardEvent) => {
    if (e.altKey || e.ctrlKey || e.metaKey) return;
    if (e.key === 'ArrowLeft' || e.key === 'ArrowRight') {
      e.preventDefault();
      props.onDrag(e.key === 'ArrowLeft' ? -RESIZE_KEY_STEP : RESIZE_KEY_STEP);
      props.onDragEnd();
    } else if (e.key === 'Enter') {
      e.preventDefault();
      props.onToggleFull();
    }
  };
  // At rest a 1 px subtle line in a 4 px transparent hit area; the brand
  // tint fills it on hover and focus (LSB-55, WUI-SH-4).
  return (
    <div
      role="separator"
      tabIndex={0}
      aria-orientation="vertical"
      aria-label={props.side === 'left' ? 'Resize the left sidebar' : 'Resize the right sidebar'}
      aria-valuenow={Math.round(props.value)}
      aria-valuemin={Math.round(props.min)}
      aria-valuemax={Math.round(Math.max(props.min, props.max))}
      title="Drag or use the arrow keys to resize; double-click or Enter for full width"
      class={`group relative w-1 flex-none cursor-col-resize touch-none transition-colors before:absolute before:inset-y-0 before:left-1/2 before:w-px before:-translate-x-1/2 before:bg-bdr-subtle hover:bg-brand/50 focus-visible:bg-brand/70 focus-visible:outline-none`}
      data-testid={`task-details-${props.side}-resize-handle`}
      onPointerDown={start}
      onKeyDown={onKeyDown}
      onDblClick={() => props.onToggleFull()}
    />
  );
}

function ResizableShell(props: TaskDetailsShellProps): JSX.Element {
  let root: HTMLDivElement | undefined;
  const [left, setLeft] = createSignal(288);
  // The right sidebar's width as dragged; until then an even split of the room
  // the left sidebar leaves between the centre and it, so the changes
  // sidebar's tab bar fits one row (the operator, 2026-11-19).
  const [rightDragged, setRight] = createSignal<number | null>(null);
  const [dragging, setDragging] = createSignal(false);
  // The shell's own width, followed as the window (or the Storybook canvas) resizes.
  const [rootWidth, setRootWidth] = createSignal(1440);
  const width = () => rootWidth();
  // The room the centre and the right sidebar share: the shell less the left
  // sidebar and the resize handles (RS-AREQ19: the two equal within 1 px).
  const shared = () =>
    width() -
    (props.layout.isTaskListVisible ? left() + HANDLE_PX : 0) -
    (props.layout.isFilesVisible ? HANDLE_PX : 0);
  const right = () => Math.max(MIN_SIDEBAR, rightDragged() ?? Math.floor(shared() / 2));
  onMount(() => {
    if (!root) return;
    // A dragged quiet scrollbar stays shown when the pointer leaves its area.
    onCleanup(trackScrollbarActivity(root));
    setRootWidth(root.clientWidth || 1440);
    collapseRightIfCramped();
    if (typeof ResizeObserver === 'undefined') return;
    const observer = new ResizeObserver(() => setRootWidth(root?.clientWidth || 1440));
    observer.observe(root);
    onCleanup(() => observer.disconnect());
  });
  // TDP-18 and the 900 px row of task-details.md § 3.1: the room the right
  // sidebar has beside a centre at its minimum, with the left sidebar as
  // dragged (or its default) and the handles.
  const leftPart = () => (props.layout.isTaskListVisible ? left() + HANDLE_PX : 0);
  const rightRoom = () => width() - leftPart() - HANDLE_PX - MIN_CENTER;
  /** Whether an even split of that room leaves the centre its minimum. */
  const evenSplitFits = () => width() - leftPart() - HANDLE_PX >= 2 * MIN_CENTER;
  /**
   * Where the room is under the right sidebar's minimum (but both sidebars
   * still sit beside the centre: `side-by-side`), the opened right sidebar
   * overlays the centre at its minimum width instead of narrowing the left
   * sidebar or the centre.
   */
  const rightOverlaysCentre = () =>
    props.rightYieldsToCentre === true &&
    props.layout.isFilesVisible &&
    !props.expanded &&
    presentation() === 'side-by-side' &&
    rightRoom() < MIN_SIDEBAR;
  const fitted = () =>
    fitSidebarWidths({
      width: width(),
      left: left(),
      right: right(),
      leftVisible: props.layout.isTaskListVisible,
      rightVisible: props.layout.isFilesVisible && !rightOverlaysCentre(),
    });
  // The centre's minimum with the resize handles beside it (as fitSidebarWidths).
  const centreFloor = () =>
    MIN_CENTER +
    HANDLE_PX * (Number(props.layout.isTaskListVisible) + Number(props.layout.isFilesVisible));
  const clamp = (w: number, other: number) =>
    Math.max(MIN_SIDEBAR, Math.min(w, width() - other - centreFloor()));
  // The other sidebar's width as drawn (fitted to the shell), not as dragged:
  // below the widths that fit both, the drawn one is narrower, and measuring
  // against the dragged one would stop (and widen) a sidebar too early.
  const otherWidth = (side: 'left' | 'right') => fitted()[side === 'left' ? 'right' : 'left'];
  const toggleFull = (side: 'left' | 'right') =>
    props.onExpandedChange?.(props.expanded === side ? null : side);
  // Where the pointer would have put the edge, unclamped, since the drag began:
  // the width stops at the centre's minimum, but the pointer goes on.
  let raw: number | undefined;
  // Dragging a sidebar past the centre's minimum (by FULL_WIDTH_OVERSHOOT)
  // widens it to the full width, with the fast animation.
  const drag = (side: 'left' | 'right', dx: number) => {
    // Once widened, the rest of the drag is ignored and leaves the widening's
    // animation running (a drag turns transitions off).
    if (props.expanded) return;
    // A drag of either sidebar ends the even split: the right one keeps the
    // width it is drawn at from then on.
    // A right sidebar not drawn beside the centre (hidden, or overlaying it)
    // keeps the width it would open at, never the 0 px it takes now.
    if (rightDragged() === null) setRight(fitted().right > 0 ? fitted().right : right());
    setDragging(true);
    // From the width as drawn, which a narrow shell fits below the dragged one.
    raw = (raw ?? fitted()[side]) + (side === 'left' ? dx : -dx);
    if (raw > width() - otherWidth(side) - centreFloor() + FULL_WIDTH_OVERSHOOT) {
      raw = undefined;
      setDragging(false);
      props.onExpandedChange?.(side);
      return;
    }
    const next = clamp(raw, otherWidth(side));
    if (side === 'left') setLeft(next);
    else setRight(next);
  };
  const dragEnd = () => {
    raw = undefined;
    setDragging(false);
  };
  // How the sidebars sit at this width (shell-layout.ts, WUI-SH-12): beside
  // the centre, one at a time, or one as a full-screen overlay.
  const presentation = () => sidebarPresentation(width());
  const overlayMode = () => presentation() === 'overlay';
  // The sidebar shown last, the one that stays where only one fits.
  const [lastShown, setLastShown] = createSignal<'left' | 'right'>('right');
  createEffect(
    on(
      () => [props.layout.isTaskListVisible, props.layout.isFilesVisible, presentation()] as const,
      ([left, right, mode], prev) => {
        const [wasLeft, wasRight, wasMode] = prev ?? [left, right, mode];
        if (left && !wasLeft) setLastShown('left');
        if (right && !wasRight) setLastShown('right');
        if (mode === 'side-by-side') {
          if (wasMode !== 'side-by-side') props.onSidebarsFit?.();
          return;
        }
        const hide = (side: 'left' | 'right') => props.onSidebarHide?.(side, 'layout');
        if (mode === 'overlay' && wasMode !== 'overlay') {
          // The window narrowed past the centre's room: the sidebars beside
          // it hide (the page alone); a toggle then opens one as an overlay.
          if (left) hide('left');
          if (right) hide('right');
          return;
        }
        // Only one fits: opening one hides the other.
        if (left && right) hide(untrack(lastShown) === 'left' ? 'right' : 'left');
      },
    ),
  );
  // TDP-18 / task-details.md § 3.1: below the width at which the even split
  // leaves the centre its 360 px minimum (288 + 4 + 2 × 360 + 4 = 1,016 px
  // with the default left sidebar), the page opens with the right sidebar
  // hidden for the width, its toggle visible; the user's choice is kept, and
  // widening past that width shows it again (`onSidebarsFit`). Only at the
  // opening: a sidebar the user then opens stays open.
  let rightCollapsedForRoom = false;
  function collapseRightIfCramped() {
    if (!props.rightYieldsToCentre) return;
    if (rightDragged() !== null || props.expanded) return;
    if (presentation() !== 'side-by-side') return;
    if (!props.layout.isFilesVisible || evenSplitFits()) return;
    rightCollapsedForRoom = true;
    props.onSidebarHide?.('right', 'layout');
  }
  createEffect(
    on(evenSplitFits, fits => {
      if (!fits || !rightCollapsedForRoom) return;
      rightCollapsedForRoom = false;
      if (!untrack(() => props.layout.isFilesVisible)) props.onSidebarsFit?.();
    }),
  );
  /** The sidebar shown as the full-screen overlay, if any. */
  const overlaySide = (): 'left' | 'right' | null => {
    if (!overlayMode()) return null;
    const left = props.layout.isTaskListVisible;
    const right = props.layout.isFilesVisible;
    if (left && right) return lastShown();
    return left ? 'left' : right ? 'right' : null;
  };
  const overlayLabel = (side: 'left' | 'right') =>
    props.sidebarLabels?.[side] ?? OVERLAY_LABELS[side];
  const closeOverlay = (side: 'left' | 'right') => {
    if (props.expanded) props.onExpandedChange?.(null);
    // A look at the sidebar where it does not fit; closing it keeps the
    // user's choice for a wider window.
    props.onSidebarHide?.(side, 'layout');
  };
  const asides: Partial<Record<'left' | 'right', HTMLElement>> = {};
  // While an overlay is open: the page behind it does not scroll, the focus
  // moves to its close button and stays inside it (the Tab trap below), and
  // on close it returns to what opened it (the toggle).
  createEffect(
    on(overlaySide, side => {
      if (!side || typeof document === 'undefined') return;
      const html = document.documentElement;
      const overflow = html.style.overflow;
      html.style.overflow = 'hidden';
      const opener = document.activeElement;
      queueMicrotask(() =>
        asides[side]
          ?.querySelector<HTMLElement>(`[data-testid="task-details-${side}-overlay-close"]`)
          ?.focus(),
      );
      onCleanup(() => {
        html.style.overflow = overflow;
        if (untrack(overlaySide) !== null) return;
        const toggle = document.querySelector<HTMLElement>(
          `[data-testid="task-details-${side}-sidebar-toggle"]`,
        );
        const back = opener instanceof HTMLElement && opener.isConnected ? opener : toggle;
        back?.focus();
      });
    }),
  );
  const trapFocus = (side: 'left' | 'right', e: KeyboardEvent) => {
    const panel = asides[side];
    if (e.key !== 'Tab' || overlaySide() !== side || !panel) return;
    const items = tabbables(panel);
    if (items.length === 0) return;
    const first = items[0]!;
    const last = items[items.length - 1]!;
    const active = document.activeElement;
    if (e.shiftKey && (active === first || !panel.contains(active))) {
      e.preventDefault();
      last.focus();
    } else if (!e.shiftKey && (active === last || !panel.contains(active))) {
      e.preventDefault();
      first.focus();
    }
  };
  onMount(() => {
    const onKey = (e: KeyboardEvent) => {
      // Escape in a field is the field's (a draft, a composition), not the layout's.
      if (e.key !== 'Escape' || e.defaultPrevented || isEditable(e.target)) return;
      const side = overlaySide();
      if (side) {
        e.preventDefault();
        closeOverlay(side);
      } else if (props.expanded) {
        e.preventDefault();
        props.onExpandedChange?.(null);
      }
    };
    document.addEventListener('keydown', onKey);
    onCleanup(() => document.removeEventListener('keydown', onKey));
  });
  const sideStyle = (side: 'left' | 'right'): JSX.CSSProperties => {
    if (overlayMode()) return {};
    if (side === 'right' && rightOverlaysCentre()) return { width: `${MIN_SIDEBAR}px` };
    const full = props.expanded === side;
    const hidden = props.expanded !== null && props.expanded !== undefined && !full;
    return {
      width: full ? '100%' : hidden ? '0px' : `${fitted()[side]}px`,
      transition: dragging() ? 'none' : 'width var(--motion-duration-fast) var(--motion-ease-out)',
    };
  };
  const centerHidden = () =>
    !overlayMode() && (props.expanded === 'left' || props.expanded === 'right');
  // A sidebar shows whenever its toggle is on, at every width: beside the
  // centre, narrowed to fit (`fitSidebarWidths`), or, where it no longer fits
  // beside it, as the full-screen overlay (a breakpoint that hid it whatever
  // the toggle said made the toggle look dead).
  const asideClass = (side: 'left' | 'right') => {
    if (overlaySide() === side) return 'absolute inset-0 z-30 flex';
    if (overlayMode()) return 'hidden';
    if (side === 'right' && rightOverlaysCentre())
      return 'absolute inset-y-0 right-0 z-20 flex border-l border-bdr shadow-lg';
    return 'flex flex-none';
  };
  // Shown as the overlay, the sidebar is a modal dialog named after it.
  const isOverlay = (side: 'left' | 'right') => overlaySide() === side;
  const handles = () => !props.expanded && !overlayMode();
  return (
    <div
      ref={root}
      class={`scrollbars-autohide relative flex h-full min-h-0 min-w-0 overflow-hidden bg-surface-section ${props.class ?? ''}`}
      data-testid={props.testId ?? 'task-details-shell'}
      data-expanded={props.expanded ?? undefined}
      data-sidebars={presentation()}
    >
      <Show when={props.layout.isTaskListVisible}>
        <aside
          ref={el => (asides.left = el)}
          // No border of its own: the resize handle after it draws the one
          // 1 px line between it and the centre (a border beside the handle's
          // line read as a double rule), and maximized it has no neighbour.
          class={`@container ${asideClass('left')} flex-col overflow-hidden bg-surface-section`}
          style={sideStyle('left')}
          data-testid="task-details-task-list-panel"
          onKeyDown={e => trapFocus('left', e)}
          role={isOverlay('left') ? 'dialog' : undefined}
          aria-modal={isOverlay('left') ? 'true' : undefined}
          aria-label={isOverlay('left') ? overlayLabel('left') : undefined}
          data-overlay={isOverlay('left') ? '' : undefined}
        >
          <Show when={overlaySide() === 'left'}>
            <OverlayBar
              label={overlayLabel('left')}
              side="left"
              onClose={() => closeOverlay('left')}
            />
          </Show>
          {props.taskList}
        </aside>
        <Show when={handles()}>
          <ResizeHandle
            side="left"
            value={left()}
            min={MIN_SIDEBAR}
            max={width() - otherWidth('left') - centreFloor()}
            onDrag={dx => drag('left', dx)}
            onDragEnd={dragEnd}
            onToggleFull={() => toggleFull('left')}
          />
        </Show>
      </Show>

      <section
        class="flex min-w-0 flex-1 flex-col overflow-hidden bg-surface-section"
        classList={{ hidden: centerHidden() }}
        // Under an overlay the page is inert: no focus, no pointer, no
        // assistive technology (the overlay is modal).
        inert={overlaySide() !== null || undefined}
        aria-hidden={overlaySide() !== null ? 'true' : undefined}
        data-testid="task-details-activity-panel"
      >
        {props.center}
      </section>

      <Show when={props.layout.isFilesVisible}>
        <Show when={handles() && !rightOverlaysCentre()}>
          <ResizeHandle
            side="right"
            value={right()}
            min={MIN_SIDEBAR}
            max={width() - otherWidth('right') - centreFloor()}
            onDrag={dx => drag('right', dx)}
            onDragEnd={dragEnd}
            onToggleFull={() => toggleFull('right')}
          />
        </Show>
        <aside
          ref={el => (asides.right = el)}
          class={`@container ${asideClass('right')} min-w-0 flex-col overflow-hidden bg-surface-section`}
          style={sideStyle('right')}
          data-testid="task-details-files-panel"
          data-overlays-centre={rightOverlaysCentre() ? '' : undefined}
          onKeyDown={e => trapFocus('right', e)}
          role={isOverlay('right') ? 'dialog' : undefined}
          aria-modal={isOverlay('right') ? 'true' : undefined}
          aria-label={isOverlay('right') ? overlayLabel('right') : undefined}
          data-overlay={isOverlay('right') ? '' : undefined}
        >
          <Show when={overlaySide() === 'right'}>
            <OverlayBar
              label={overlayLabel('right')}
              side="right"
              onClose={() => closeOverlay('right')}
            />
          </Show>
          {/* The place a call panel takes while it is open (WCALL-AREQ4). */}
          <RightSidebarSlot>{props.files}</RightSidebarSlot>
        </aside>
      </Show>
    </div>
  );
}

function FixedShell(props: TaskDetailsShellProps): JSX.Element {
  return (
    <div
      ref={element => onMount(() => onCleanup(trackScrollbarActivity(element)))}
      class={`scrollbars-autohide flex h-full min-h-0 min-w-0 overflow-hidden bg-surface-section ${props.class ?? ''}`}
      data-testid={props.testId ?? 'task-details-shell'}
    >
      <Show when={props.layout.isTaskListVisible}>
        <aside
          class={`
            ${props.taskListAlwaysVisible ? 'flex' : 'hidden'} w-72 flex-shrink-0 flex-col overflow-hidden border-r ${props.taskListAlwaysVisible ? '' : 'lg:flex'}
            border-bdr-subtle bg-surface-section
          `}
          data-testid="task-details-task-list-panel"
        >
          {props.taskList}
        </aside>
      </Show>

      <section
        class={`
          flex min-w-0 flex-1 flex-col overflow-hidden bg-surface-section
          ${props.layout.isFilesVisible ? 'xl:border-r xl:border-bdr-subtle' : ''}
        `}
        data-testid="task-details-activity-panel"
      >
        {props.center}
      </section>

      <Show when={props.layout.isFilesVisible}>
        <aside
          class={`${props.filesAlwaysVisible ? 'flex' : 'hidden xl:flex'} min-w-0 w-96 flex-none flex-col overflow-hidden bg-surface-section`}
          data-testid="task-details-files-panel"
        >
          {props.files}
        </aside>
      </Show>
    </div>
  );
}

export default TaskDetailsShell;
