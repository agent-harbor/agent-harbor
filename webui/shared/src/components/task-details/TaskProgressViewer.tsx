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
 * Triggered by clicking any progress bar (dashboard cards, sidebar, top bar).
 * From the top bar it is `anchored`: a popup under its pie, like the bar's
 * other popups (share, open in IDE), not a full-screen dialog; its top row
 * shows the branch with a copy button in place of the title (the operator,
 * 2026-11-19). Elsewhere it stays a dialog.
 */

import { createSignal, onCleanup, onMount, Show, type JSX } from 'solid-js';
import { MilestoneTracker } from './MilestoneTracker.js';
import { SessionGraph } from './SessionGraph.js';
import type { Milestone } from '../../viewmodel/milestone-vm.js';
import type { SessionInfo } from '../../viewmodel/session-breadcrumbs-vm.js';

// =============================================================================
// Types
// =============================================================================

export type ViewMode = 'milestones' | 'sessions';

export interface TaskProgressViewerProps {
  isOpen: boolean;
  onClose: () => void;
  taskName?: string;
  /** Milestones data */
  milestones: Milestone[];
  currentMilestone?: string;
  /** Sessions data */
  sessions: SessionInfo[];
  currentSessionId: string;
  onNavigate: (sessionId: string) => void;
  /**
   * A popup under its trigger (the caller's `relative` box) instead of a
   * dialog: no backdrop; a click outside it and `anchor`, or Escape, closes it.
   */
  anchored?: boolean;
  /** The trigger's box, whose clicks are the trigger's own (anchored). */
  anchor?: HTMLElement | undefined;
  /** The branch the top row shows, with a copy button (anchored). */
  branch?: string | null | undefined;
  /** Copies the branch (the page's clipboard service). */
  onCopyBranch?: () => void;
  /** The last copy's outcome, for the button's feedback. */
  branchCopy?: 'idle' | 'copied' | 'failed';
}

// =============================================================================
// Component
// =============================================================================

/** The [Milestones | Sessions] switch. */
function ViewToggle(props: { mode: ViewMode; onMode: (mode: ViewMode) => void }): JSX.Element {
  const button = (mode: ViewMode, label: string, extra = '') => (
    <button
      type="button"
      onClick={() => props.onMode(mode)}
      aria-pressed={props.mode === mode}
      class={`cursor-pointer px-2.5 py-1 text-[10px] transition-colors ${extra} ${
        props.mode === mode ? 'bg-cyan-500/15 text-cyan-400' : 'text-muted hover:text-primary'
      }`}
    >
      {label}
    </button>
  );
  return (
    <div class="flex flex-none overflow-hidden rounded-md border border-white/[0.08]">
      {button('milestones', 'Milestones')}
      {button('sessions', 'Sessions', 'border-l border-white/[0.08]')}
    </div>
  );
}

/** The anchored popup's branch: the name, selectable, and a copy button. */
function BranchCopy(props: {
  branch: string;
  onCopy?: (() => void) | undefined;
  state: 'idle' | 'copied' | 'failed';
}): JSX.Element {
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
        title={`Branch ${props.branch}`}
        data-testid="task-progress-branch-name"
      >
        {props.branch}
      </span>
      <Show when={props.onCopy}>
        {onCopy => (
          <button
            type="button"
            class="flex h-5 flex-none cursor-pointer items-center rounded px-1 text-[10px] text-muted transition-colors hover:bg-surface-hover hover:text-primary focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-brand/50"
            onClick={() => onCopy()()}
            aria-label={`Copy branch ${props.branch}`}
            title={
              props.state === 'failed' ? 'The clipboard refused the copy' : 'Copy the branch name'
            }
            data-testid="task-progress-branch-copy"
            data-state={props.state}
          >
            <Show
              when={props.state === 'idle'}
              fallback={props.state === 'copied' ? 'Copied' : 'Copy failed'}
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

  onMount(() => {
    if (!props.anchored || typeof document === 'undefined') return;
    // A click outside the popup and its trigger, or Escape, closes it.
    const onPointer = (event: PointerEvent) => {
      if (!props.isOpen) return;
      const target = event.target as Node | null;
      if (target && (popup?.contains(target) || props.anchor?.contains(target))) return;
      props.onClose();
    };
    const onKey = (event: KeyboardEvent) => {
      if (event.key === 'Escape' && props.isOpen) {
        event.preventDefault();
        props.onClose();
      }
    };
    document.addEventListener('pointerdown', onPointer);
    document.addEventListener('keydown', onKey);
    onCleanup(() => {
      document.removeEventListener('pointerdown', onPointer);
      document.removeEventListener('keydown', onKey);
    });
  });

  const content = () => (
    <div class="flex-1 overflow-y-auto">
      <Show when={viewMode() === 'milestones'}>
        <div class="p-4">
          <MilestoneTracker
            milestones={props.milestones}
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

  if (props.anchored) {
    return (
      <Show when={props.isOpen}>
        <div
          ref={popup}
          class="absolute left-0 top-full z-50 mt-1 flex max-h-[70vh] w-[28rem] max-w-[calc(100vw-1rem)] flex-col overflow-hidden rounded-lg border border-bdr bg-surface-card shadow-lg shadow-black/40"
          role="dialog"
          aria-label="Milestones and sessions"
          data-testid="task-progress-viewer"
          data-anchored=""
        >
          <div class="flex flex-none items-center gap-3 border-b border-bdr px-3 py-2">
            <ViewToggle mode={viewMode()} onMode={setViewMode} />
            <Show when={props.branch}>
              {branch => (
                <BranchCopy
                  branch={branch()}
                  onCopy={props.onCopyBranch}
                  state={props.branchCopy ?? 'idle'}
                />
              )}
            </Show>
          </div>
          {content()}
        </div>
      </Show>
    );
  }

  return (
    <Show when={props.isOpen}>
      <div
        class="fixed inset-0 z-50 flex items-center justify-center p-4 bg-black/60 backdrop-blur-sm"
        onClick={() => props.onClose()}
        data-testid="task-progress-viewer"
      >
        <div
          class="w-full max-w-lg max-h-[80vh] bg-surface-page border border-bdr rounded-xl shadow-2xl shadow-black/50 flex flex-col overflow-hidden"
          onClick={e => e.stopPropagation()}
        >
          {/* Header with toggle */}
          <div class="flex items-center justify-between px-4 py-2.5 border-b border-bdr flex-shrink-0">
            <div class="flex items-center gap-3">
              <ViewToggle mode={viewMode()} onMode={setViewMode} />
              <Show when={props.taskName}>
                <span class="text-xs text-secondary truncate">{props.taskName}</span>
              </Show>
            </div>
            <button
              onClick={() => props.onClose()}
              class="text-muted hover:text-primary cursor-pointer p-1"
            >
              ✕
            </button>
          </div>

          {content()}
        </div>
      </div>
    </Show>
  );
}

export default TaskProgressViewer;
