/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The task-details page's right sidebar: its existing file list, plus the
 * changes sidebar (RS-AREQ9..RS-AREQ14) in the session's branch scope behind a
 * two-button switch. The existing content is passed through untouched, so the
 * page behaves as before until the operator opens "Changes".
 */

import { Show, children, createSignal, type JSX } from 'solid-js';

import { ChangesSidebar } from './ChangesSidebar';
import { resolveChangesApi } from './changes-client';
import { TASK_PAGE_DEFAULT_RIGHT_PANEL } from './changes-config';

export interface FilesOrChangesProps {
  /** The page's existing file panels. */
  files: JSX.Element;
  /** The focused session; without one only Files is offered. */
  sessionId: string | undefined;
  onOpenConversation?: (conversationId: string) => void;
  onOpenSession?: (sessionId: string) => void;
}

export function FilesOrChanges(props: FilesOrChangesProps): JSX.Element {
  const [panel, setPanel] = createSignal<'files' | 'changes'>(TASK_PAGE_DEFAULT_RIGHT_PANEL);
  // Build the page's file panels once: they are used as the no-session fallback and inside the
  // switch, and reading `props.files` twice would build (and lose the state of) two subtrees.
  const files = children(() => props.files);
  const search = () => (typeof window !== 'undefined' ? window.location.search : '');

  const tabClass = (active: boolean) =>
    `px-2 py-1 text-xs ${active ? 'font-medium text-heading' : 'text-secondary hover:text-heading'}`;

  return (
    <Show when={props.sessionId} fallback={files()}>
      {sessionId => (
        <div class="flex min-h-0 flex-1 flex-col" data-testid="files-or-changes">
          <div
            class="flex gap-1 border-b border-bdr bg-surface-card px-2"
            role="group"
            aria-label="Right panel"
          >
            <button
              type="button"
              class={tabClass(panel() === 'files')}
              aria-pressed={panel() === 'files'}
              data-testid="right-panel-files"
              onClick={() => setPanel('files')}
            >
              Files
            </button>
            <button
              type="button"
              class={tabClass(panel() === 'changes')}
              aria-pressed={panel() === 'changes'}
              data-testid="right-panel-changes"
              onClick={() => setPanel('changes')}
            >
              Changes
            </button>
          </div>
          {/* Files stays mounted (hidden) so its filters and loaded diffs survive a switch. */}
          <div class="flex min-h-0 flex-1 flex-col" classList={{ hidden: panel() !== 'files' }}>
            {files()}
          </div>
          <Show when={panel() === 'changes'}>
            <ChangesSidebar
              class="min-h-0 flex-1"
              api={resolveChangesApi(search())}
              scope={{ kind: 'branch', sessionId: sessionId() }}
              {...(props.onOpenConversation
                ? { onOpenConversation: props.onOpenConversation }
                : {})}
              {...(props.onOpenSession ? { onOpenSession: props.onOpenSession } : {})}
            />
          </Show>
        </div>
      )}
    </Show>
  );
}
