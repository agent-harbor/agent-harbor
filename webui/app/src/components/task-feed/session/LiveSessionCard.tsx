/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * LiveSessionCard — the dashboard's session card with everything but the
 * dashboard's own contexts: it follows its session's events
 * (`useSessionLiveActivity`), reads a finished session's change summary, mints
 * share links, and renders the pure `SessionCardView` through a
 * `SessionCardVM`. What it reaches comes from `SessionCardServicesContext`;
 * selection, Stop, Cancel and notices are its host's. The dashboard's
 * `SessionCard` wraps it with the dashboard's contexts; the left sidebar
 * renders it as its session cards when it is widened (WHOME-AREQ3).
 */

import { Show, createMemo, createResource, createSignal, type JSX } from 'solid-js';

import { type Session } from '../../../lib/api.js';
import { useSessionCardServices } from '../../../contexts/SessionCardServicesContext';
import { useSessionLiveActivity } from './useSessionLiveActivity';
import { useSessionCardWatch } from './useSessionCardWatch';
import { SessionCardView } from './SessionCardView';
import { SessionCardVM } from '../../../viewmodel/session-card-vm';
import { formatDiffSummary } from '../../../viewmodel/task-diff-summary-vm';

export interface LiveSessionCardProps {
  session: Session;
  isSelected: boolean;
  onSelect: () => void;
  onStop: () => void;
  onCancel: () => void;
  /** A notice for the person (the dashboard's toasts); absent: none. */
  notify?: (kind: 'success' | 'error', message: string) => void;
  /** Rows shown inside the card, under its actions (the left sidebar's sub-sessions). */
  footer?: JSX.Element;
}

type ShareScope = 'branch' | 'snapshot';

type ShareDialogState = {
  scope: ShareScope;
  ttlHours: number;
  url: string | undefined;
  error: string | undefined;
  isCreating: boolean;
  copied: boolean;
};

const TTL_OPTIONS_HOURS = [1, 6, 12, 24, 72, 168] as const;

function copyToClipboard(text: string): Promise<void> {
  if (typeof navigator !== 'undefined' && navigator.clipboard) {
    return navigator.clipboard.writeText(text);
  }
  if (typeof document === 'undefined') {
    return Promise.reject(new Error('Clipboard API is not available.'));
  }
  const textarea = document.createElement('textarea');
  textarea.value = text;
  textarea.setAttribute('readonly', '');
  textarea.style.position = 'fixed';
  textarea.style.left = '-9999px';
  document.body.appendChild(textarea);
  textarea.select();
  try {
    if (!document.execCommand('copy')) {
      throw new Error('Clipboard copy command was rejected.');
    }
    return Promise.resolve();
  } catch (error) {
    return Promise.reject(error);
  } finally {
    textarea.remove();
  }
}

/**
 * Subscribes to live activity via SSE, constructs a SessionCardVM, and passes
 * the resulting view props to SessionCardView.
 */
export const LiveSessionCard = (props: LiveSessionCardProps) => {
  const addToast = (kind: 'success' | 'error', message: string) => props.notify?.(kind, message);
  const [shareDialog, setShareDialog] = createSignal<ShareDialogState | null>(null);

  const session = () => props.session;
  // The card's compact cost chip and its watch stream (M12a): the figure comes from the
  // card-level watch on HTTP/2 and from the session list's cost field on HTTP/1.1.
  const cardWatch = useSessionCardWatch(session);
  const {
    sessionStatus,
    awaitingInput,
    awaitingInputSource,
    liveActivityLines,
    canStop,
    canCancel,
  } = useSessionLiveActivity(session);
  const shareableScopes = createMemo(() => {
    const current = session();
    return {
      branch: current.agentharborfsBranchId,
      snapshot: current.headSnapshot?.id,
    };
  });
  const defaultShareScope = createMemo<ShareScope | null>(() => {
    const scopes = shareableScopes();
    if (scopes.branch) return 'branch';
    if (scopes.snapshot) return 'snapshot';
    return null;
  });

  const openShareDialog = () => {
    const scope = defaultShareScope();
    if (scope === null) {
      addToast('error', 'This task does not have an AgentHarborFS branch or snapshot to share.');
      return;
    }
    setShareDialog({
      scope,
      ttlHours: 24,
      url: undefined,
      error: undefined,
      isCreating: false,
      copied: false,
    });
  };

  const createShareUrl = async () => {
    const dialog = shareDialog();
    if (!dialog || dialog.isCreating) return;
    const identifier = shareableScopes()[dialog.scope];
    if (!identifier) {
      setShareDialog({
        ...dialog,
        error: `No ${dialog.scope} identifier is available for this task.`,
      });
      return;
    }

    setShareDialog({ ...dialog, isCreating: true, error: undefined, copied: false });
    try {
      const response = await createShare({
        identifier,
        scope: dialog.scope,
        ttl: `${dialog.ttlHours}h`,
      });
      setShareDialog(previous =>
        previous
          ? {
              ...previous,
              url: response.url,
              isCreating: false,
              error: undefined,
              copied: false,
            }
          : previous,
      );
    } catch (error) {
      setShareDialog(previous =>
        previous
          ? {
              ...previous,
              isCreating: false,
              error: error instanceof Error ? error.message : String(error),
            }
          : previous,
      );
    }
  };

  const copyShareUrl = async () => {
    const dialog = shareDialog();
    if (!dialog?.url) return;
    try {
      await copyToClipboard(dialog.url);
      setShareDialog({ ...dialog, copied: true });
      addToast('success', 'Share URL copied to clipboard.');
    } catch (error) {
      setShareDialog({
        ...dialog,
        copied: false,
        error: error instanceof Error ? error.message : 'Failed to copy share URL.',
      });
    }
  };

  // Terminal statuses for which we fetch diff data
  // Both resource-axis states are terminal, so a `finished` session's diff is
  // fetched like any other ended session's. Mirrors `SessionStatus::is_terminal`
  // (`crates/ah-rest-api-contract/src/types.rs`).
  const TERMINAL_STATUSES = new Set([
    'completed',
    'failed',
    'cancelled',
    'stopped',
    'interrupted',
    'finished',
    'reclaimed',
  ]);

  const isTerminal = createMemo(() => TERMINAL_STATUSES.has(sessionStatus()));
  const hasDiffAnchor = createMemo(() => {
    const current = session();
    return Boolean(current.agentharborfsBranchId || current.baseSnapshot || current.headSnapshot);
  });

  const { diffSession, createShare } = useSessionCardServices();
  // Fetch diff data for terminal sessions to populate changeSummary
  const [diffData] = createResource(
    () => (isTerminal() && hasDiffAnchor() ? session().id : null),
    async (id: string) => {
      try {
        return await diffSession(id);
      } catch {
        return null;
      }
    },
  );

  const changeSummary = createMemo((): string | undefined => {
    const data = diffData();
    if (!data || !isTerminal()) return undefined;
    if (data.filesChanged === 0 && data.linesAdded === 0 && data.linesRemoved === 0) {
      return undefined;
    }
    return formatDiffSummary(data.filesChanged, data.linesAdded, data.linesRemoved);
  });

  // Build the VM reactively — SolidJS will re-run this memo when any
  // upstream signal changes, producing fresh view props.
  const viewProps = createMemo(() => {
    const vm = new SessionCardVM({
      session: {
        ...session(),
        awaiting_input: awaitingInput(),
        awaiting_input_source: awaitingInputSource(),
      },
      isSelected: props.isSelected,
      sessionStatus: sessionStatus(),
      activityLines: liveActivityLines(),
      canStop: canStop(),
      canCancel: canCancel(),
      changeSummary: changeSummary(),
      canShare: defaultShareScope() !== null,
      onSelect: () => props.onSelect(),
      onStop: () => props.onStop(),
      onCancel: () => props.onCancel(),
      onShare: openShareDialog,
    });
    return vm.viewProps;
  });

  return (
    <>
      <SessionCardView
        {...viewProps()}
        costChip={cardWatch.costChip()}
        rootRef={cardWatch.rootRef}
        footer={props.footer}
      />
      <Show when={shareDialog()}>
        {dialog => (
          <div
            class="fixed inset-0 z-50 flex items-center justify-center bg-black/55 px-4"
            role="dialog"
            aria-modal="true"
            aria-labelledby={`share-task-title-${session().id}`}
            data-testid="share-task-dialog"
            onClick={event => {
              if (event.currentTarget === event.target) {
                setShareDialog(null);
              }
            }}
          >
            <div class="popup-surface w-full max-w-md p-4">
              <div class="mb-4 flex items-start justify-between gap-3">
                <div>
                  <h2
                    id={`share-task-title-${session().id}`}
                    class="text-sm font-semibold text-primary"
                  >
                    Share task
                  </h2>
                  <p class="mt-1 text-xs text-muted">{session().prompt}</p>
                </div>
                <button
                  type="button"
                  class="rounded border border-bdr px-2 py-1 text-xs text-secondary hover:bg-surface-hover"
                  aria-label="Close share dialog"
                  onClick={() => setShareDialog(null)}
                >
                  Close
                </button>
              </div>

              <div class="space-y-4">
                <div>
                  <label class="mb-1 block text-xs font-medium text-secondary" for="share-scope">
                    Scope
                  </label>
                  <select
                    id="share-scope"
                    data-testid="share-scope-picker"
                    class="w-full rounded border border-bdr bg-surface-page px-2 py-1.5 text-sm text-primary"
                    value={dialog().scope}
                    onChange={event =>
                      setShareDialog({
                        ...dialog(),
                        scope: event.currentTarget.value as ShareScope,
                        url: undefined,
                        copied: false,
                        error: undefined,
                      })
                    }
                  >
                    <option value="branch" disabled={!shareableScopes().branch}>
                      Branch
                    </option>
                    <option value="snapshot" disabled={!shareableScopes().snapshot}>
                      Snapshot
                    </option>
                  </select>
                </div>

                <div>
                  <div class="mb-1 flex items-center justify-between gap-3">
                    <label class="text-xs font-medium text-secondary" for="share-ttl">
                      TTL
                    </label>
                    <span class="text-xs text-muted" data-testid="share-ttl-value">
                      {dialog().ttlHours}h
                    </span>
                  </div>
                  <input
                    id="share-ttl"
                    data-testid="share-ttl-slider"
                    type="range"
                    min="0"
                    max={TTL_OPTIONS_HOURS.length - 1}
                    step="1"
                    value={TTL_OPTIONS_HOURS.indexOf(
                      dialog().ttlHours as (typeof TTL_OPTIONS_HOURS)[number],
                    )}
                    class="w-full"
                    onInput={event =>
                      setShareDialog({
                        ...dialog(),
                        ttlHours:
                          TTL_OPTIONS_HOURS[Number.parseInt(event.currentTarget.value, 10)] ?? 24,
                        url: undefined,
                        copied: false,
                        error: undefined,
                      })
                    }
                  />
                </div>

                <Show when={dialog().url}>
                  {url => (
                    <textarea
                      data-testid="share-url-output"
                      readOnly
                      rows="3"
                      class="w-full resize-none rounded border border-bdr bg-surface-page p-2 font-mono text-xs text-primary"
                    >
                      {url()}
                    </textarea>
                  )}
                </Show>

                <Show when={dialog().error}>
                  {message => (
                    <p class="rounded border border-red-500/30 bg-red-500/10 px-2 py-1.5 text-xs text-red-300">
                      {message()}
                    </p>
                  )}
                </Show>

                <div class="flex justify-end gap-2">
                  <button
                    type="button"
                    class="rounded border border-bdr px-3 py-1.5 text-sm text-secondary hover:bg-surface-hover"
                    disabled={dialog().isCreating}
                    onClick={() => void createShareUrl()}
                    data-testid="share-create-button"
                  >
                    {dialog().isCreating ? 'Creating...' : 'Create URL'}
                  </button>
                  <button
                    type="button"
                    class="rounded border border-brand/40 bg-brand/15 px-3 py-1.5 text-sm text-primary hover:bg-brand/25 disabled:cursor-not-allowed disabled:opacity-60"
                    disabled={!dialog().url}
                    onClick={() => void copyShareUrl()}
                    data-testid="share-copy-button"
                  >
                    {dialog().copied ? 'Copied' : 'Copy'}
                  </button>
                </div>
              </div>
            </div>
          </div>
        )}
      </Show>
    </>
  );
};
