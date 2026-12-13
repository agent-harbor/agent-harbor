/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Read-Only Viewer shell (Session-Sharing M4, `Session-Sharing.md`
 * §"Read-Only Viewer").
 *
 * A non-interactive projection of the session event stream that **reuses the
 * owner's own timeline and diff components** in a shell that hides every
 * interactive affordance:
 *
 *   - no `InstructionsCard` (no prompt/continue/fork composer),
 *   - no fork/branch controls (the timeline is mounted `readOnly`, so no
 *     `BranchInsertionPoint`s and no hero "stop" button render),
 *   - no Manager popup / live-agents row (the breadcrumbs' Manager surface is
 *     simply never mounted here).
 *
 * It shows a "viewing a shared session" banner naming the owner and the share
 * scope. Live sessions stream over the SSE manager (replay-from-cursor then
 * tail); completed sessions replay from the same reused components. Content the
 * viewer may see is scrubbed server-side by the redaction filter, so this shell
 * carries no client-side trust boundary.
 */

import { For, Show, createSignal } from 'solid-js';

import { format, t, verbatim } from '@agent-harbor/webui-shared/l10n';

import { ActivityFeed, type ActivityFeedProps } from './ActivityFeed';
import { ModifiedFiles } from '@agent-harbor/webui-shared/components/task-details/ModifiedFiles';
import { FileDiff } from '@agent-harbor/webui-shared/components/task-details/FileDiff';
import { SuggestComposer } from '@agent-harbor/webui-shared/components/task-details/SuggestComposer';
import { ComposerTextarea } from '@agent-harbor/webui-shared/components/common/ComposerTextarea';
import type { SuggestionVM } from '@agent-harbor/webui-shared/viewmodel/suggestion-vm';
import {
  SharedSessionTimeline,
  type SharedSessionRecordingBoundary,
} from './SharedSessionTimeline';
import type { ModifiedFile } from '@agent-harbor/webui-shared/components/task-details/file-types';

/**
 * A roster entry for the shared **presence strip** (Session-Sharing M8): who is
 * here, who is typing / driving. Derived from `GET /participants`.
 */
export interface PresenceParticipant {
  /** Roster participant id. */
  id: string;
  /** Display name shown in the strip. */
  name: string;
  /** Role label (`owner` | `collaborator` | `channel` | `agent` | …). */
  role?: string;
  /** Roster liveness (`active` | `idle` | `left`). */
  state?: 'active' | 'idle' | 'left';
  /** Whether this participant is currently composing (soft, optimistic). */
  typing?: boolean;
  /** Whether this participant holds a live drive grant. */
  driving?: boolean;
}

export interface SharedSessionViewProps {
  /** The shared session being viewed. */
  sessionId: string;
  /** Display name of the session owner, shown in the banner. */
  ownerName?: string;
  /** The share scope (e.g. "Anyone with the link"), shown in the banner. */
  shareScope?: string;
  /** Durable history to hydrate before/while the live stream tails. */
  initialEvents?: ActivityFeedProps['initialEvents'];
  /**
   * SSE subscription seam. Defaults to the shared session SSE manager
   * (replay-from-cursor then live tail); overridden in tests.
   */
  subscribeToSessionEvents?: ActivityFeedProps['subscribeToSessionEvents'];
  /** Files changed in the session, rendered with the owner's diff components. */
  modifiedFiles?: ModifiedFile[];
  /** Resolve the unified diff text for a file path. */
  diffFor?: (path: string) => string;

  // -- Session-Sharing M16: follower seek control + FS-moment browse/diff --
  /**
   * The M13 recording RPC + snapshot-diff boundary. When provided, the read-only
   * viewer renders the timeline scrubber (seek-by-moment) beneath the reused
   * timeline and, for a scrubbed moment correlated with an AgentHarborFS filesystem
   * snapshot, an affordance to browse/diff that snapshot. Omitted in drive-mode
   * or when the session has no recording.
   */
  recording?: SharedSessionRecordingBoundary;

  // -- Session-Sharing M8: Collaborative Driving --
  /**
   * The link is a **drive** grant: render the co-driver InstructionsCard so the
   * grantee can steer the agent. When false/omitted the shell stays read-only
   * (Session-Sharing M4), rendering none of the interactive composer.
   */
  driveMode?: boolean;
  /** Roster for the shared presence strip (who is here / typing / driving). */
  participants?: PresenceParticipant[];
  /** Submit a co-driver message (posts to `POST /shared/{id}/drive`). */
  onDriveSubmit?: (text: string) => void;
  /** Notify that this co-driver started/stopped composing (soft coordination). */
  onComposingChange?: (composing: boolean) => void;
  /**
   * Someone else is composing right now — shows the soft coordination hint
   * (optimistic, not a hard lock).
   */
  someoneElseComposing?: boolean;

  // -- Session-Sharing M9: Moderated Driving (Suggest-and-Approve) --
  /**
   * The link is a **suggest** grant (or a drive grant capped at suggest because
   * the grantee lacks `task.steer`): render the {@link SuggestComposer} so the
   * grantee can *propose* a message that is held for an approver instead of
   * steering the agent directly. Mutually exclusive with `driveMode`.
   */
  suggestMode?: boolean;
  /**
   * The {@link SuggestionVM} backing the suggest composer (posts to
   * `POST /sessions/{id}/suggestions`). Required when `suggestMode` is set.
   */
  suggestVm?: SuggestionVM;
  /**
   * Fired after a suggestion is submitted; receives `true` when it auto-approved
   * on submit (delivered immediately).
   */
  onSuggestSubmitted?: (autoApproved: boolean) => void;
}

/**
 * The shared presence strip (Session-Sharing M8): who is here, who is
 * typing/driving, derived from the roster. Read-only and shown to every
 * participant (viewers, suggesters, drivers).
 */
function PresenceStrip(props: { participants: PresenceParticipant[] }) {
  const here = () => props.participants.filter(p => p.state !== 'left');
  return (
    <div
      class="flex flex-wrap items-center gap-1.5 border-b border-bdr bg-surface px-4 py-1.5 text-[11px]"
      data-testid="presence-strip"
      role="status"
      aria-label={format(t`Session participants`)}
    >
      <span class="font-semibold text-muted">
        {format(t({ comment: 'Leads the list of the people viewing the shared session.' })`Here:`)}
      </span>
      <Show
        when={here().length > 0}
        fallback={
          <span class="text-muted">
            {format(t({ comment: 'Nobody else is viewing the shared session.' })`just you`)}
          </span>
        }
      >
        <For each={here()}>
          {p => (
            <span
              class="inline-flex items-center gap-1 rounded-full border border-bdr bg-surface-muted px-2 py-0.5"
              data-testid="presence-participant"
              data-participant-id={p.id}
              data-driving={p.driving ? 'true' : 'false'}
              data-typing={p.typing ? 'true' : 'false'}
              data-state={p.state ?? 'active'}
            >
              <span
                class={`h-1.5 w-1.5 rounded-full ${
                  p.state === 'idle' ? 'bg-status-waiting' : 'bg-status-success'
                }`}
                aria-hidden="true"
              />
              <span class="text-heading" dir="auto">
                {p.name}
              </span>
              <Show when={p.driving}>
                <span class="text-brand" data-testid="presence-driving">
                  {format(
                    t({
                      comment: 'A participant is steering the agent of the shared session.',
                    })`driving`,
                  )}
                </span>
              </Show>
              <Show when={p.typing}>
                <span class="text-muted italic" data-testid="presence-typing">
                  {format(t`typing…`)}
                </span>
              </Show>
            </span>
          )}
        </For>
      </Show>
    </div>
  );
}

export function SharedSessionView(props: SharedSessionViewProps) {
  const [searchQuery, setSearchQuery] = createSignal('');
  const [statusFilter, setStatusFilter] = createSignal('all');
  const [draft, setDraft] = createSignal('');

  const handleDriveSubmit = () => {
    const text = draft().trim();
    if (text.length === 0) return;
    props.onDriveSubmit?.(text);
    setDraft('');
    props.onComposingChange?.(false);
  };

  const files = () => props.modifiedFiles ?? [];
  const visibleFiles = () => {
    const query = searchQuery().trim().toLowerCase();
    return files().filter(file => {
      const matchesStatus = statusFilter() === 'all' || file.status === statusFilter();
      const matchesQuery = query === '' || file.path.toLowerCase().includes(query);
      return matchesStatus && matchesQuery;
    });
  };

  return (
    <div class="flex h-full min-h-0 flex-col" data-testid="shared-session-view">
      {/* "Viewing a shared session" banner (owner + scope). */}
      <div
        class="flex flex-wrap items-center gap-x-2 gap-y-1 border-b border-bdr bg-surface-muted px-4 py-2 text-xs text-muted"
        data-testid="shared-session-banner"
        role="status"
      >
        <span class="font-semibold text-heading">{format(t`Viewing a shared session`)}</span>
        <Show when={props.ownerName}>
          {owner => (
            <span data-testid="shared-session-owner">
              {(() => {
                const ownerName = owner();
                return format(
                  t({
                    comment: 'ownerName is the display name of the session owner.',
                  })`shared by ${ownerName}`,
                );
              })()}
            </span>
          )}
        </Show>
        <Show when={props.shareScope}>
          <span aria-hidden="true">·</span>
          <span data-testid="shared-session-scope">{props.shareScope}</span>
        </Show>
        <span aria-hidden="true">·</span>
        <span>
          {props.driveMode
            ? format(
                t({ comment: 'The viewer may steer the agent of the shared session.' })`co-driving`,
              )
            : props.suggestMode
              ? format(
                  t({
                    comment: 'The viewer may propose messages that the owner approves.',
                  })`suggesting`,
                )
              : format(t`read-only`)}
        </span>
      </div>

      {/* Shared presence strip (who is here / typing / driving). */}
      <Show when={props.participants && props.participants.length > 0}>
        <PresenceStrip participants={props.participants!} />
      </Show>

      <div class="flex min-h-0 flex-1 flex-row">
        {/* Reused owner timeline, mounted read-only (no branch / stop / answer). */}
        <div class="flex min-h-0 flex-1 flex-col">
          <ActivityFeed
            sessionId={props.sessionId}
            initialEventsOwnerSessionId={props.sessionId}
            readOnly
            class="min-h-0 flex-1"
            {...(props.initialEvents !== undefined ? { initialEvents: props.initialEvents } : {})}
            {...(props.subscribeToSessionEvents !== undefined
              ? { subscribeToSessionEvents: props.subscribeToSessionEvents }
              : {})}
          />

          {/* Follower seek control (Session-Sharing M16): timeline scrubber +
              moment↔AgentHarborFS-snapshot browse/diff. Only mounted when the route
              wires the recording boundary. */}
          <Show when={props.recording}>
            <SharedSessionTimeline sessionId={props.sessionId} recording={props.recording!} />
          </Show>

          {/* Co-driver InstructionsCard (Session-Sharing M8) — only when the
              link is a drive grant. In view mode the shell stays read-only and
              renders NO composer (Session-Sharing M4). */}
          <Show when={props.driveMode}>
            <div
              class="border-t border-bdr bg-surface-overlay p-3"
              data-testid="co-driver-instructions-card"
            >
              {/* Soft coordination hint: optimistic, not a hard lock. */}
              <Show when={props.someoneElseComposing}>
                <div
                  class="mb-2 rounded border border-status-waiting/30 bg-status-waiting-bg px-2 py-1 text-[11px] text-status-waiting-text"
                  data-testid="coordination-hint"
                  role="status"
                >
                  {format(
                    t`Someone else is composing — coordinate to avoid contradictory instructions.`,
                  )}
                </div>
              </Show>
              <ComposerTextarea
                value={draft()}
                onInput={e => {
                  setDraft(e.currentTarget.value);
                  props.onComposingChange?.(e.currentTarget.value.trim().length > 0);
                }}
                onKeyDown={e => {
                  if ((e.ctrlKey || e.metaKey) && e.key === 'Enter') {
                    e.preventDefault();
                    handleDriveSubmit();
                  }
                }}
                placeholder={format(t`Steer the agent as a co-driver…`)}
                class="block w-full rounded border border-bdr bg-transparent p-2 text-[12px] text-primary outline-none placeholder-muted focus:border-brand/40"
                data-testid="co-driver-input"
                aria-label={format(t`Co-driver message`)}
              />
              <div class="mt-1.5 flex items-center justify-between">
                <span class="text-[10px] text-muted">
                  {format(
                    t({
                      comment:
                        'Followed by the tag the agent sees before each message, [from: you (guest)], which is not translated.',
                    })`Your messages reach the agent as`,
                  )}{' '}
                  <span class="font-mono" dir="ltr">
                    {/* The tag the server puts before a guest's message: never translated. */}
                    {format(verbatim('[from: you (guest)]'))}
                  </span>
                </span>
                <button
                  type="button"
                  onClick={handleDriveSubmit}
                  disabled={draft().trim().length === 0}
                  class="rounded border border-status-success/40 bg-status-success-bg px-3 py-1 text-[11px] font-bold text-status-success-text transition-colors hover:bg-status-success/20 disabled:cursor-not-allowed disabled:opacity-50"
                  data-testid="co-driver-submit"
                >
                  {format(t`Send`)}
                </button>
              </div>
            </div>
          </Show>

          {/* Suggest composer (Session-Sharing M9) — only for a suggest-mode
              grantee. Proposals are held for the owner to approve before they
              reach the agent; the shell otherwise stays read-only. */}
          <Show when={props.suggestMode && props.suggestVm}>
            <SuggestComposer
              vm={props.suggestVm!}
              {...(props.onSuggestSubmitted !== undefined
                ? { onSubmitted: props.onSuggestSubmitted }
                : {})}
            />
          </Show>
        </div>

        {/* Reused owner diff components, read-only. */}
        <div
          class="hidden min-h-0 w-96 flex-col border-s border-bdr md:flex"
          data-testid="shared-session-files"
        >
          <ModifiedFiles
            files={visibleFiles()}
            searchQuery={searchQuery()}
            onSearchChange={setSearchQuery}
            statusFilter={statusFilter()}
            onStatusFilterChange={setStatusFilter}
            onFileSelect={() => undefined}
            emptyMessage={format(t`No file changes in this shared session.`)}
          />
          <div class="min-h-0 flex-1 overflow-y-auto">
            <For each={visibleFiles()}>
              {(file, index) => (
                <FileDiff
                  file={file}
                  index={index()}
                  totalFiles={visibleFiles().length}
                  onNavigate={() => undefined}
                  diffContent={props.diffFor?.(file.path) ?? ''}
                />
              )}
            </For>
          </div>
        </div>
      </div>
    </div>
  );
}

export default SharedSessionView;
