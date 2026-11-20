/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * SessionCard — Connected wrapper component.
 *
 * This component reads from SolidJS contexts (SessionContext, DraftContext,
 * FocusContext) and the useSessionLiveActivity hook, then delegates all
 * rendering to the pure SessionCardView via a SessionCardVM.
 *
 * Consumers import `SessionCard` with the same props interface as before:
 * `{ session: Session }`. This is a drop-in replacement for the original
 * monolithic component.
 */

import { Show, createMemo, createResource, createSignal } from 'solid-js';

import { type Session } from '../../../lib/api.js';
import { useSession } from '../../../contexts/SessionContext';
import { useDrafts } from '../../../contexts/DraftContext';
import { useFocus } from '../../../contexts/FocusContext';
import { useToast } from '../../../contexts/ToastContext';
import { useSessionCardServices } from '../../../contexts/SessionCardServicesContext';
import { useSessionLiveActivity } from './useSessionLiveActivity';
import { useSessionCardWatch } from './useSessionCardWatch';
import { SessionCardView } from './SessionCardView';
import { SessionCardVM } from '../../../viewmodel/session-card-vm';
import { formatDiffSummary } from '../../../viewmodel/task-diff-summary-vm';

type SessionCardProps = {
  session: Session;
};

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
 * Connected SessionCard wrapper.
 *
 * Reads context values, subscribes to live activity via SSE, constructs a
 * SessionCardVM, and passes the resulting view props to SessionCardView.
 */
export const SessionCard = (props: SessionCardProps) => {
  const { filteredSessions, stopSession, cancelSession, selectedSessionId, setSelectedSessionId } =
    useSession();
  const { drafts } = useDrafts();
  const { keyboardSelectedIndex, setKeyboardSelectedIndex, setSessionFocus } = useFocus();
  const { addToast } = useToast();
  const [shareDialog, setShareDialog] = createSignal<ShareDialogState | null>(null);

  const session = () => props.session;
  const {
    sessionStatus,
    awaitingInput,
    awaitingInputSource,
    liveActivityLines,
    canStop,
    canCancel,
  } = useSessionLiveActivity(session);
  const cardWatch = useSessionCardWatch(session);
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

  // Compute the card's global index among all items (drafts + sessions)
  const sessionIndex = createMemo(() => {
    const sessions = filteredSessions();
    return sessions.findIndex(item => item.id === session().id);
  });

  const globalIndex = createMemo(() => {
    const idx = sessionIndex();
    if (idx < 0) return idx;
    return drafts().length + idx;
  });

  const isSelected = createMemo(() => {
    const idx = globalIndex();
    return selectedSessionId() === session().id || (idx >= 0 && keyboardSelectedIndex() === idx);
  });

  const handleSelect = () => {
    const idx = globalIndex();
    if (idx < 0) return;
    setKeyboardSelectedIndex(idx);
    setSessionFocus(session().id);
    setSelectedSessionId(session().id);
  };

  const handleStop = () => {
    void stopSession(session().id);
  };

  const handleCancel = () => {
    cancelSession(session().id);
  };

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
      isSelected: isSelected(),
      sessionStatus: sessionStatus(),
      activityLines: liveActivityLines(),
      canStop: canStop(),
      canCancel: canCancel(),
      changeSummary: changeSummary(),
      canShare: defaultShareScope() !== null,
      onSelect: handleSelect,
      onStop: handleStop,
      onCancel: handleCancel,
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
            <div class="w-full max-w-md rounded-lg border border-bdr bg-surface-card p-4 shadow-xl">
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
