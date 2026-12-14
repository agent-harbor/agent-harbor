/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * One spec document opened in the Specs tab (specs/Specialized-Spec-Renderers.md
 * SSR-AREQ4, SSR-AREQ5): a header with the way back, the document's path and
 * kind, and the view switch — Rendered (its specialized renderer, or the plain
 * view), Diff (the session's change, the same diff panel as every tab) and
 * Source (the file as written). It loads the document through the session
 * file route and the record's patches (`loadSpecDocument`).
 */

import {
  createMemo,
  createResource,
  createSignal,
  For,
  Match,
  Show,
  Switch,
  untrack,
  type JSX,
} from 'solid-js';

import type { FileChange } from '../changes-api';
import type { UiActionsApi } from '../ui-actions';
import { fileStatusText, toModifiedFile } from '../changes-vm';
import type { CommentDestination } from '@agent-harbor/webui-shared/components/common/CommentComposer';
import { format, t } from '@agent-harbor/webui-shared/l10n';

import { SIDEBAR_CARD } from '../AreqCard';
import { ChangedFilesPanel } from '../ChangedFilesPanel';
import { rendererFor, hasSpecializedRenderer, type SpecRenderContext } from './registry';
import { loadSpecDocument, type SpecFileRead } from './spec-document';
import type { SpecDocument } from './spec-kinds';

export type SpecDocumentMode = 'rendered' | 'diff' | 'source';

export interface SpecDocumentViewProps {
  doc: SpecDocument;
  /** The session whose workspace holds the document (the branch's). */
  sessionId: string | undefined;
  read: SpecFileRead | undefined;
  /** The branch label under the path. */
  branchLabel?: string;
  filter: string;
  onBack: () => void;
  onSend?: (text: string) => Promise<void>;
  /** The UI action service the renderer writes its edits through (absent: read-only). */
  actions?: UiActionsApi;
  sendDestination: CommentDestination;
  initialMode?: SpecDocumentMode;
  initialSourcePath?: string;
  /** The renderer's initial state (stories, tests). */
  initialRenderer?: Record<string, string>;
}

/** A change of the document's files' patches reloads it (the poll's new record). */
function docSignature(doc: SpecDocument): string {
  return doc.files.map(f => `${f.path}:${f.status}:${f.patch?.length ?? 0}`).join('|');
}

export function SpecDocumentView(props: SpecDocumentViewProps): JSX.Element {
  const renderer = () => rendererFor(props.doc.kind);
  const specialized = () => hasSpecializedRenderer(props.doc.kind);
  const [mode, setMode] = createSignal<SpecDocumentMode>(props.initialMode ?? 'rendered');
  const [sourcePath, setSourcePath] = createSignal<string | undefined>(props.initialSourcePath);
  // Keyed by the files' signature, not the document object: a poll that
  // brings the same record does not reload (nor remount the renderer).
  const signature = createMemo(() => `${props.sessionId ?? ''}#${docSignature(props.doc)}`);
  const [loaded] = createResource(signature, () =>
    untrack(() =>
      loadSpecDocument({ doc: props.doc, sessionId: props.sessionId, read: props.read }),
    ),
  );
  const sources = createMemo(() =>
    (loaded()?.files ?? []).filter(f => f.head !== undefined || f.base !== undefined),
  );
  const source = createMemo(() => {
    const files = sources();
    const want = sourcePath();
    return files.find(f => f.path === want) ?? files[0];
  });
  const diffFiles = (): FileChange[] => props.doc.files;
  const patches = createMemo(() => new Map(props.doc.files.map(f => [f.path, f.patch ?? ''])));
  const openSource = (path: string) => {
    setSourcePath(path);
    setMode('source');
  };

  return (
    <section
      class="flex min-w-0 flex-col gap-2"
      data-testid="spec-document"
      data-kind={props.doc.kind}
      data-mode={mode()}
      aria-label={props.doc.key}
    >
      <header class="flex flex-col gap-1.5 border-b border-bdr-subtle pb-2">
        <div class="flex min-w-0 items-center gap-2">
          <button
            type="button"
            class="btn btn-ghost btn-sm flex-none"
            data-testid="spec-document-back"
            onClick={() => props.onBack()}
          >
            <span class="inline-block rtl:-scale-x-100" aria-hidden="true">
              ←
            </span>{' '}
            {format(t({ comment: 'back to the list of spec documents' })`Specs`)}
          </button>
          <span
            class="min-w-0 flex-1 truncate font-mono text-xs text-heading"
            dir="ltr"
            title={props.doc.key}
          >
            {props.doc.key}
          </span>
        </div>
        <div class="flex flex-wrap items-center gap-2">
          <div class="segmented" role="tablist" aria-label={format(t`Document view`)}>
            <For each={['rendered', 'diff', 'source'] as const}>
              {m => (
                <button
                  type="button"
                  role="tab"
                  class="segmented-item"
                  aria-selected={mode() === m}
                  data-testid={`spec-document-mode-${m}`}
                  onClick={() => setMode(m)}
                >
                  {m === 'rendered'
                    ? specialized()
                      ? renderer().label
                      : format(t({ ctx: 'document view' })`Rendered`)
                    : m === 'diff'
                      ? format(t({ ctx: 'document view' })`Diff`)
                      : format(t({ ctx: 'document view' })`Source`)}
                </button>
              )}
            </For>
          </div>
          <Show when={props.branchLabel}>
            <span class="min-w-0 truncate text-[11px] text-muted" dir="ltr">
              {props.branchLabel}
            </span>
          </Show>
        </div>
      </header>

      <Show when={(loaded()?.errors.length ?? 0) > 0}>
        <div
          class="rounded-md border border-status-warning/40 bg-status-warning-bg px-2.5 py-1.5 text-xs"
          data-testid="spec-document-errors"
        >
          <p class="font-medium text-status-warning-text">
            {format(t`Some files could not be read`)}
          </p>
          <ul class="font-mono text-[11px] text-secondary" dir="ltr">
            <For each={loaded()!.errors}>
              {e => (
                <li>
                  {e.path}: {e.message}
                </li>
              )}
            </For>
          </ul>
        </div>
      </Show>

      <Switch>
        <Match when={mode() === 'diff'}>
          <ChangedFilesPanel
            testId="spec-document-diff"
            class={`overflow-hidden ${SIDEBAR_CARD}`}
            title={props.doc.key}
            files={diffFiles().map(toModifiedFile)}
            diffFor={path => patches().get(path) ?? ''}
          />
        </Match>
        <Match when={loaded.loading && !loaded()}>
          <p class="p-2 text-xs text-muted">{format(t`Loading the document…`)}</p>
        </Match>
        <Match when={loaded.error}>
          <p class="p-2 text-xs text-status-error-text">
            {(() => {
              const reason = String(loaded.error);
              return format(
                t({
                  comment: 'reason: the error, as reported',
                })`The document could not be loaded: ${reason}`,
              );
            })()}
          </p>
        </Match>
        <Match when={mode() === 'source' && loaded()}>
          <div class="flex flex-col gap-1.5" data-testid="spec-document-source">
            <Show when={sources().length > 1}>
              <select
                class="h-7 w-full min-w-0 ps-2 font-mono text-xs"
                dir="ltr"
                aria-label={format(t({ ctx: 'a file to show' })`File`)}
                data-testid="spec-document-source-file"
                value={source()?.path ?? ''}
                onChange={e => setSourcePath(e.currentTarget.value)}
              >
                <For each={sources()}>
                  {f => (
                    <option value={f.path}>
                      {f.path.slice(props.doc.key.length + 1) || f.path}
                      {f.status === 'unchanged' ? '' : ` (${fileStatusText(f.status)})`}
                    </option>
                  )}
                </For>
              </select>
            </Show>
            <pre
              dir="ltr"
              class="overflow-x-auto whitespace-pre rounded-lg border border-bdr-subtle bg-surface-inset p-2.5 font-mono text-xs leading-5 text-primary"
              data-testid="spec-document-source-text"
              data-path={source()?.path}
            >
              {source()?.head ?? source()?.base ?? ''}
            </pre>
          </div>
        </Match>
        <Match when={loaded()}>
          {doc => (
            <div data-testid="spec-document-rendered">
              {renderer().render(
                // Getters: the renderer mounts once and follows the poll's reloads.
                Object.defineProperties(
                  {
                    onOpenSource: openSource,
                    ...(props.onSend ? { onSend: props.onSend } : {}),
                    ...(props.sessionId ? { sessionId: props.sessionId } : {}),
                    ...(props.actions ? { actions: props.actions } : {}),
                    ...(props.initialRenderer ? { initial: props.initialRenderer } : {}),
                  } as SpecRenderContext,
                  {
                    loaded: { get: doc, enumerable: true },
                    filter: { get: () => props.filter, enumerable: true },
                    sendDestination: { get: () => props.sendDestination, enumerable: true },
                  },
                ),
              )}
            </div>
          )}
        </Match>
      </Switch>
    </section>
  );
}
