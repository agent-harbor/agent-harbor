/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { Present } from '../common/Present';
import { getStatusBadge, type ModifiedFile } from './file-types.js';
import { LineCounts } from './ModifiedFiles.js';
import { SESSION_CARD_SURFACE } from '../task-feed/session/SessionCardView.js';
import { DiffViewer } from './DiffViewer.js';
import { formatBytes } from '../../lib/pipe-bytes.js';
import { Show, onCleanup, onMount } from 'solid-js';
import { format, t, tn, verbatim } from '../../l10n';

export type FilePreviewState = {
  loading: boolean;
  error?: string;
  metadata?: {
    binary: boolean;
    contentType?: string;
    sizeBytes?: number;
    snapshotId?: string;
  };
  text?: string;
  bytesLoaded?: number;
  contentRange?: string;
};

type FileDiffProps = {
  file: ModifiedFile;
  index: number;
  totalFiles: number;
  onNavigate: (direction: 'prev' | 'next', currentIndex: number) => void;
  onLoadFullFile?: (file: ModifiedFile) => void;
  onLoadDiff?: ((file: ModifiedFile) => void) | undefined;
  diffContent: string;
  diffState?:
    | {
        loading?: boolean | undefined;
        error?: string | undefined;
      }
    | undefined;
  preview?: FilePreviewState;
};

/** The busy label of the header's and the placeholder's load buttons. */
const loadingLabel = () => format(t`Loading…`);
const loadFullFileLabel = () => format(t`Load Full File`);
const previousFileLabel = () => format(t`Previous file`);
const nextFileLabel = () => format(t`Next file`);

export const FileDiff = (props: FileDiffProps) => {
  let root: HTMLDivElement | undefined;
  let requestedDiffPath: string | undefined;
  const file = () => props.file;
  const anchorId = () => {
    const currentFile = file();
    return currentFile.path.replace(/[^a-zA-Z0-9]/g, '-').toLowerCase();
  };
  const badge = () => getStatusBadge(file().status);
  /** The path's directory and file name (its stem and extension): the directory truncates first. */
  const pathParts = () => {
    const path = file().path;
    const slash = path.lastIndexOf('/');
    const name = path.slice(slash + 1);
    const dot = name.lastIndexOf('.');
    return {
      dir: slash < 0 ? '' : path.slice(0, slash),
      stem: dot > 0 ? name.slice(0, dot) : name,
      ext: dot > 0 ? name.slice(dot) : '',
    };
  };
  const handleLoadFullFile = () => props.onLoadFullFile?.(file());
  const requestDiff = (force = false) => {
    const currentFile = file();
    if (!props.onLoadDiff) return;
    if (!force) {
      if (props.diffContent) return;
      if (props.diffState?.loading) return;
      if (requestedDiffPath === currentFile.path) return;
    }
    requestedDiffPath = currentFile.path;
    props.onLoadDiff(currentFile);
  };
  const preview = () => props.preview;

  onMount(() => {
    if (!root || !props.onLoadDiff || typeof IntersectionObserver === 'undefined') return;
    const observer = new IntersectionObserver(
      entries => {
        if (!entries.some(entry => entry.isIntersecting)) return;
        requestDiff();
      },
      { rootMargin: '480px 0px' },
    );
    observer.observe(root);
    onCleanup(() => observer.disconnect());
  });

  return (
    <div
      ref={root}
      id={anchorId()}
      // Full width, never under 14rem: a shrink-to-fit parent (a centered
      // story) does not collapse it to its chip, its path being truncatable.
      class="w-full min-w-56 border-b border-bdr last:border-b-0"
    >
      {/* RSB-31/57: one row at every width (<= 48 px): the status chip, the
          path, the line counts and the actions. The path never wraps, and the
          file name (with its extension) stays whole: only the directory
          truncates, at its start ("…/changes-sidebar/"), down to "…/"; the
          name truncates only when it alone outgrows the row. To make room
          first, below 22rem the chip shows its letter and below 18rem the
          line counts go (the file list has them). The full path is the
          tooltip. Below 26rem "Load Full File" is an icon button. The actions
          are bordered small buttons (RSB-31). */}
      <div class="@container sticky top-0 z-10 border-b border-bdr-subtle bg-surface-section px-3 py-1.5">
        <div
          class="grid grid-cols-[auto_minmax(0,1fr)_auto_auto] items-center gap-x-2 @max-[22rem]:gap-x-1.5"
          data-testid="file-diff-header"
        >
          <span
            class={`chip ${badge().chip}`}
            data-testid="file-diff-status"
            title={badge().label}
            aria-label={badge().label}
          >
            <span class="@max-[22rem]:hidden">{badge().label}</span>
            <span class="hidden @max-[22rem]:inline" aria-hidden="true">
              {badge().letter}
            </span>
          </span>
          <h3
            class="flex min-w-0 whitespace-nowrap font-mono text-[13px] font-semibold leading-6 text-heading"
            data-testid="file-diff-path"
            title={file().path}
            dir="ltr"
          >
            <Show when={pathParts().dir}>
              {/* rtl: the ellipsis at the start, the end of the directory kept;
                  the path itself an ltr isolate, so its "/" stay in place. */}
              <span
                class="min-w-[2ch] truncate font-normal text-secondary [direction:rtl]"
                data-testid="file-diff-dir"
              >
                <bdi dir="ltr">{pathParts().dir}/</bdi>
              </span>
            </Show>
            {/* Never shrunk by the flex row (a sub-pixel shrink would cut its
                extension): capped at the row, less the directory's "…/";
                capped, its stem truncates and the extension stays. */}
            <span
              class="flex shrink-0"
              classList={{
                'max-w-full': !pathParts().dir,
                'max-w-[calc(100%-2ch)]': !!pathParts().dir,
              }}
              data-testid="file-diff-name"
            >
              <span class="min-w-0 truncate">{pathParts().stem}</span>
              <span class="flex-none">{pathParts().ext}</span>
            </span>
          </h3>
          <LineCounts file={file()} class="@max-[18rem]:hidden" />
          <div class="flex items-center gap-1" data-testid="file-diff-actions">
            <Show when={props.onLoadFullFile}>
              <button
                type="button"
                class="btn btn-secondary btn-sm whitespace-nowrap @max-[26rem]:w-6 @max-[26rem]:px-0"
                disabled={preview()?.loading}
                onClick={handleLoadFullFile}
                aria-label={
                  preview()?.loading ? format(t`Loading the full file`) : loadFullFileLabel()
                }
                title={format(t`Load the full file`)}
                data-testid={`load-full-file-${anchorId()}`}
              >
                <span class="@max-[26rem]:hidden">
                  {preview()?.loading ? loadingLabel() : loadFullFileLabel()}
                </span>
                <svg
                  class="hidden h-3.5 w-3.5 @max-[26rem]:block"
                  fill="none"
                  stroke="currentColor"
                  viewBox="0 0 24 24"
                  aria-hidden="true"
                >
                  <path
                    stroke-linecap="round"
                    stroke-linejoin="round"
                    stroke-width="2"
                    d="M8 4H4v4M16 4h4v4M8 20H4v-4M16 20h4v-4"
                  />
                </svg>
              </button>
            </Show>
            <button
              type="button"
              class="btn btn-secondary btn-sm w-6 px-0"
              aria-label={previousFileLabel()}
              disabled={props.index === 0}
              onClick={() => props.onNavigate('prev', props.index)}
              title={previousFileLabel()}
            >
              <svg
                class="h-3.5 w-3.5"
                fill="none"
                stroke="currentColor"
                viewBox="0 0 24 24"
                aria-hidden="true"
              >
                <path
                  stroke-linecap="round"
                  stroke-linejoin="round"
                  stroke-width="2"
                  d="M5 15l7-7 7 7"
                />
              </svg>
            </button>
            <button
              type="button"
              class="btn btn-secondary btn-sm w-6 px-0"
              aria-label={nextFileLabel()}
              disabled={props.index === props.totalFiles - 1}
              onClick={() => props.onNavigate('next', props.index)}
              title={nextFileLabel()}
            >
              <svg
                class="h-3.5 w-3.5"
                fill="none"
                stroke="currentColor"
                viewBox="0 0 24 24"
                aria-hidden="true"
              >
                <path
                  stroke-linecap="round"
                  stroke-linejoin="round"
                  stroke-width="2"
                  d="M19 9l-7 7-7-7"
                />
              </svg>
            </button>
          </div>
        </div>
      </div>

      {/* px-3: the changed-files summary's inset above it, so the summary's
          and the diff box's edges coincide (Design-System.md, "Insets and
          gutters"); pb-3: the same 12 px under the box as beside it, so the
          card's bottom edge is not a second line 8 px under the box's. */}
      <div class="px-3 pt-2 pb-3">
        <div class={`overflow-hidden rounded-md border ${SESSION_CARD_SURFACE}`}>
          <Show
            when={props.diffContent || !props.onLoadDiff}
            fallback={
              <div
                class="flex min-h-24 flex-col items-start justify-center gap-2 px-4 py-3 text-sm text-secondary"
                data-testid={`file-diff-lazy-placeholder-${anchorId()}`}
              >
                <Present
                  when={props.diffState?.error}
                  fallback={
                    <span data-testid={`file-diff-loading-state-${anchorId()}`}>
                      {props.diffState?.loading
                        ? format(t`Loading diff…`)
                        : format(t`Diff not loaded`)}
                    </span>
                  }
                >
                  {error => (
                    <span class="text-status-error" data-testid={`file-diff-error-${anchorId()}`}>
                      {error()}
                    </span>
                  )}
                </Present>
                <button
                  type="button"
                  class="btn btn-secondary btn-sm"
                  disabled={props.diffState?.loading}
                  onClick={() => requestDiff(true)}
                  data-testid={`load-diff-${anchorId()}`}
                >
                  {props.diffState?.loading ? loadingLabel() : format(t`Load diff`)}
                </button>
              </div>
            }
          >
            <DiffViewer content={props.diffContent} filePath={props.file.path} />
          </Show>
        </div>
        <Present when={preview()}>
          {state => (
            <div
              class="mt-2 rounded-md border border-bdr-subtle bg-surface-inset p-3 text-xs text-secondary"
              data-testid={`file-preview-${anchorId()}`}
            >
              <Show when={state().error}>
                <div class="text-status-error" data-testid="file-preview-error">
                  {state().error}
                </div>
              </Show>
              <Present when={!state().error && state().metadata}>
                {metadata => (
                  <>
                    {/* "Full file · text/typescript · 416 B · text": labelled, one muted line. */}
                    <div class="mb-2 flex flex-wrap items-center gap-x-1.5 gap-y-0.5 text-[11px] text-muted">
                      <span class="font-semibold uppercase tracking-wide text-secondary">
                        {format(t`Full file`)}
                      </span>
                      <span aria-hidden="true">·</span>
                      <span class="font-mono" data-testid="file-preview-content-type" dir="ltr">
                        {metadata().contentType ?? format(verbatim('application/octet-stream'))}
                      </span>
                      <span aria-hidden="true">·</span>
                      <span data-testid="file-preview-size">
                        {formatBytes(metadata().sizeBytes ?? 0)}
                      </span>
                      <span aria-hidden="true">·</span>
                      <span data-testid="file-preview-kind">
                        {metadata().binary
                          ? format(t({ ctx: 'file content kind' })`binary`)
                          : format(t({ ctx: 'file content kind' })`text`)}
                      </span>
                      <Show when={state().contentRange}>
                        <span aria-hidden="true">·</span>
                        <span class="font-mono" data-testid="file-preview-range">
                          {state().contentRange}
                        </span>
                      </Show>
                    </div>
                    <Show when={state().text !== undefined}>
                      <pre
                        class="max-h-64 overflow-auto whitespace-pre-wrap rounded border border-bdr-subtle bg-surface-elevated p-2 font-mono text-xs text-heading"
                        data-testid="file-preview-text"
                        dir="ltr"
                      >
                        {state().text}
                      </pre>
                    </Show>
                    <Show when={metadata().binary}>
                      <div class="font-mono text-muted" data-testid="file-preview-binary">
                        {bytesLoadedText(state().bytesLoaded ?? 0, metadata().snapshotId ?? '')}
                      </div>
                    </Show>
                  </>
                )}
              </Present>
            </div>
          )}
        </Present>
      </div>
    </div>
  );
};

/**
 * "N bytes loaded from snapshot <id>". The English does not vary with the
 * count; a translation may. An absent snapshot id leaves the trailing space.
 */
function bytesLoadedText(count: number, snapshot: string): string {
  return format(
    tn(
      '{$count} bytes loaded from snapshot {$snapshot}',
      '{$count} bytes loaded from snapshot {$snapshot}',
      { count, snapshot },
      { comment: 'count: bytes of the binary file loaded; snapshot: the snapshot id' },
    ),
  );
}
