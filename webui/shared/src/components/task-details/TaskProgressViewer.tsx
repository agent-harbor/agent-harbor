/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * TaskProgressViewer — Unified popup showing milestones and sessions.
 *
 * Milestones are the plan, sessions are the execution — two views of the
 * same thing. A toggle switch alternates between MilestoneTracker and
 * SessionGraph views.
 *
 * Triggered by clicking a progress pie (the top bar, the left sidebar): a
 * popup under its pie, like the bar's other popups (share, open in IDE),
 * never a full-screen dialog and without a backdrop (TDP-AREQ19, LSB-35); its
 * top row shows the branch with a copy button in place of the title (the
 * operator, 2026-11-19). It is portalled and placed by the shared anchored
 * popup position (4 px under its `anchor`, clamped to the viewport).
 */

import { createEffect, createSignal, onCleanup, Show, type JSX } from 'solid-js';
import { Portal } from 'solid-js/web';
import {
  anchoredPopupPosition,
  anchoredPopupStyle,
  type AnchoredPopupPosition,
} from '../../lib/popup-position.js';
import { format, t } from '../../l10n';
import { MilestoneTracker } from './MilestoneTracker.js';
import { copiedLabel } from './SessionHandleChip.js';
import { SessionGraph } from './SessionGraph.js';
import type { Milestone, PlanProgress } from '../../viewmodel/milestone-vm.js';
import type { SessionInfo } from '../../viewmodel/session-breadcrumbs-vm.js';

// =============================================================================
// Types
// =============================================================================

export type ViewMode = 'milestones' | 'sessions';

/** The popup's width (28 rem). */
const POPUP_WIDTH_PX = 448;

export interface TaskProgressViewerProps {
  isOpen: boolean;
  onClose: () => void;
  taskName?: string;
  /** Milestones data */
  milestones: Milestone[];
  currentMilestone?: string;
  /**
   * The overall progress when `milestones` cannot tell it (a plan known by its
   * counts); default: from `milestones`.
   */
  progress?: PlanProgress | undefined;
  /** Sessions data */
  sessions: SessionInfo[];
  currentSessionId: string;
  onNavigate: (sessionId: string) => void;
  /** @deprecated The viewer is always the anchored popup; kept for callers that still pass it. */
  anchored?: boolean;
  /**
   * The trigger the popup opens under; its clicks are the trigger's own. A
   * click outside the popup and it, or Escape, closes the popup. Without one
   * (a story) the popup renders in place.
   */
  anchor?: HTMLElement | undefined;
  /** The branch the top row shows, with a copy button (anchored). */
  branch?: string | null | undefined;
  /** Copies the branch (the page's clipboard service). */
  onCopyBranch?: () => void;
  /** The last copy's outcome, for the button's feedback. */
  branchCopy?: 'idle' | 'copied' | 'failed';
  /** Optional `/replay/canvas?...` link launching multi-session Infinite-Canvas Replay (ICSR-AREQ10). */
  replayInCanvasHref?: string | undefined;
}

// =============================================================================
// Component
// =============================================================================

/** The accessible name of a switch between views (this popup's, the output modal's). */
export const viewGroupLabel = () => format(t({ ctx: 'noun' })`View`);

/** The [Milestones | Sessions] switch. */
function ViewToggle(props: { mode: ViewMode; onMode: (mode: ViewMode) => void }): JSX.Element {
  const button = (mode: ViewMode, label: () => string) => (
    <button
      type="button"
      onClick={() => props.onMode(mode)}
      aria-pressed={props.mode === mode}
      class="segmented-item cursor-pointer"
    >
      {label()}
    </button>
  );
  return (
    <div class="segmented flex-none" role="group" aria-label={viewGroupLabel()}>
      {button('milestones', () => format(t({ ctx: 'view' })`Milestones`))}
      {button('sessions', () => format(t({ ctx: 'view' })`Sessions`))}
    </div>
  );
}

/** The anchored popup's branch: the name, selectable, and a copy button. */
function BranchCopy(props: {
  branch: string;
  onCopy?: (() => void) | undefined;
  state: 'idle' | 'copied' | 'failed';
}): JSX.Element {
  const branchTitle = () => {
    const branch = props.branch;
    return format(t({ comment: 'branch: a Git branch name' })`Branch ${branch}`);
  };
  const copyLabel = () => {
    const branch = props.branch;
    return format(t({ comment: 'branch: a Git branch name' })`Copy branch ${branch}`);
  };
  return (
    <div class="flex min-w-0 items-center gap-1" data-testid="task-progress-branch">
      <svg
        class="h-3 w-3 flex-none text-muted"
        fill="none"
        stroke="currentColor"
        viewBox="0 0 24 24"
        aria-hidden="true"
      >
        <path
          stroke-linecap="round"
          stroke-linejoin="round"
          stroke-width="2"
          d="M6 3v12m0 0a3 3 0 103 3m-3-3a3 3 0 013 3m0 0h3a6 6 0 006-6V9m0 0a3 3 0 10-3-3 3 3 0 003 3z"
        />
      </svg>
      <span
        class="min-w-0 select-text truncate font-mono text-[11px] text-secondary"
        title={branchTitle()}
        dir="ltr"
        data-testid="task-progress-branch-name"
      >
        {props.branch}
      </span>
      <Show when={props.onCopy}>
        {onCopy => (
          <button
            type="button"
            class={`flex h-6 flex-none cursor-pointer items-center rounded px-1.5 text-[11px] transition-colors hover:bg-surface-hover hover:text-primary focus-ring ${
              props.state === 'failed' ? 'font-medium text-status-error-text' : 'text-muted'
            }`}
            onClick={() => onCopy()()}
            aria-label={copyLabel()}
            title={
              props.state === 'failed'
                ? format(t`The clipboard refused the copy`)
                : format(t`Copy the branch name`)
            }
            data-testid="task-progress-branch-copy"
            data-state={props.state}
          >
            <Show
              when={props.state === 'idle'}
              fallback={props.state === 'copied' ? copiedLabel() : format(t`Copy failed`)}
            >
              <svg
                class="h-3.5 w-3.5"
                fill="none"
                stroke="currentColor"
                viewBox="0 0 24 24"
                aria-hidden="true"
              >
                <rect x="9" y="9" width="11" height="11" rx="2" stroke-width="2" />
                <path d="M5 15V5a2 2 0 012-2h10" stroke-width="2" stroke-linecap="round" />
              </svg>
            </Show>
          </button>
        )}
      </Show>
    </div>
  );
}

export function TaskProgressViewer(props: TaskProgressViewerProps): JSX.Element {
  const [viewMode, setViewMode] = createSignal<ViewMode>('milestones');
  let popup: HTMLDivElement | undefined;

  const [position, setPosition] = createSignal<AnchoredPopupPosition | null>(null);

  // While open: placed under its anchor (again when the window resizes), and
  // a click outside it and its anchor, or Escape, closes it.
  createEffect(() => {
    if (!props.isOpen || typeof document === 'undefined') return;
    const place = () => {
      const anchor = props.anchor;
      setPosition(anchor ? anchoredPopupPosition(anchor, POPUP_WIDTH_PX, { side: 'below' }) : null);
    };
    place();
    const onPointer = (event: PointerEvent) => {
      const target = event.target as Node | null;
      if (target && (popup?.contains(target) || props.anchor?.contains(target))) return;
      props.onClose();
    };
    const onKey = (event: KeyboardEvent) => {
      if (event.key === 'Escape') {
        event.preventDefault();
        props.onClose();
        props.anchor?.focus?.();
      }
    };
    document.addEventListener('pointerdown', onPointer);
    document.addEventListener('keydown', onKey);
    window.addEventListener('resize', place);
    onCleanup(() => {
      document.removeEventListener('pointerdown', onPointer);
      document.removeEventListener('keydown', onKey);
      window.removeEventListener('resize', place);
    });
  });

  const content = () => (
    <div class="popup-scroll flex-1">
      <Show when={viewMode() === 'milestones'}>
        <div class="p-4">
          <MilestoneTracker
            milestones={props.milestones}
            progress={props.progress}
            {...(props.currentMilestone ? { currentMilestone: props.currentMilestone } : {})}
          />
        </div>
      </Show>
      <Show when={viewMode() === 'sessions'}>
        <SessionGraph
          sessions={props.sessions}
          currentSessionId={props.currentSessionId}
          onNavigate={props.onNavigate}
        />
      </Show>
    </div>
  );

  const panel = () => (
    <div
      ref={popup}
      class={`popup-surface z-50 flex max-h-[70vh] w-[28rem] max-w-[calc(100vw-1rem)] flex-col overflow-hidden ${
        position() ? 'fixed' : ''
      }`}
      style={position() ? anchoredPopupStyle(position()!) : {}}
      role="dialog"
      aria-label={format(t`Milestones and sessions`)}
      data-testid="task-progress-viewer"
      data-anchored=""
    >
      <div class="flex flex-none items-center gap-3 border-b border-bdr-subtle px-3 py-2">
        <ViewToggle mode={viewMode()} onMode={setViewMode} />
        <Show
          when={props.branch}
          fallback={
            <Show when={props.taskName}>
              <span class="min-w-0 truncate text-xs text-secondary" dir="auto">
                {props.taskName}
              </span>
            </Show>
          }
        >
          {branch => (
            <BranchCopy
              branch={branch()}
              onCopy={props.onCopyBranch}
              state={props.branchCopy ?? 'idle'}
            />
          )}
        </Show>
        <Show when={props.replayInCanvasHref && props.sessions.length > 0}>
          <a
            href={props.replayInCanvasHref!}
            class="ms-auto flex-none rounded border border-bdr-subtle px-2 py-0.5 text-[11px] font-medium text-brand hover:bg-surface-hover"
            data-testid="replay-in-canvas-link"
          >
            {format(t`Replay in Canvas`)}
          </a>
        </Show>
      </div>
      {content()}
    </div>
  );

  return (
    <Show when={props.isOpen}>
      <Show when={props.anchor} fallback={panel()}>
        <Portal>{panel()}</Portal>
      </Show>
    </Show>
  );
}

export default TaskProgressViewer;
