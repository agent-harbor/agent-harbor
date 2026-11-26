/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { cleanup, fireEvent, render, screen } from '@solidjs/testing-library';
import { createSignal } from 'solid-js';
import { afterEach, describe, expect, it, vi } from 'vitest';

import type { FilePreviewState } from '@agent-harbor/webui-shared/components/task-details/FileDiff';
import type { ModifiedFile } from '@agent-harbor/webui-shared/components/task-details/file-types';
import { ChangedFilesPanel } from '../ChangedFilesPanel';

const FILE: ModifiedFile = {
  path: 'docs/readme.txt',
  status: 'modified',
  linesAdded: 1,
  linesRemoved: 0,
};
const DIFF = 'diff --git a/docs/readme.txt b/docs/readme.txt\n@@ -1 +1,2 @@\n base\n+added line\n';

/** Selects the contents of `el`, as a drag of the mouse would. */
function selectAll(el: HTMLElement): void {
  const range = document.createRange();
  range.selectNodeContents(el);
  const selection = window.getSelection()!;
  selection.removeAllRanges();
  selection.addRange(range);
}

describe('ChangedFilesPanel', () => {
  afterEach(() => {
    window.getSelection()?.removeAllRanges();
    cleanup();
  });

  it('shows the full file that "Load Full File" fetched', () => {
    const [previews, setPreviews] = createSignal<Record<string, FilePreviewState>>({});
    const onLoadFullFile = vi.fn((file: ModifiedFile) =>
      setPreviews({
        [file.path]: {
          loading: false,
          metadata: { binary: false, contentType: 'text/plain', sizeBytes: 12 },
          text: 'full file text',
          contentRange: 'bytes 0-11/12',
        },
      }),
    );
    render(() => (
      <ChangedFilesPanel
        files={[FILE]}
        diffFor={() => DIFF}
        onLoadFullFile={onLoadFullFile}
        previewFor={path => previews()[path]}
      />
    ));
    expect(screen.queryByTestId('file-preview-docs-readme-txt')).toBeNull();
    fireEvent.click(screen.getByTestId('load-full-file-docs-readme-txt'));
    expect(onLoadFullFile).toHaveBeenCalledWith(FILE);
    const preview = screen.getByTestId('file-preview-docs-readme-txt');
    expect(preview.querySelector('[data-testid="file-preview-text"]')?.textContent).toBe(
      'full file text',
    );
    expect(preview.querySelector('[data-testid="file-preview-kind"]')?.textContent).toBe('text');
  });

  it('offers no comment on a selection without onComment', () => {
    render(() => <ChangedFilesPanel files={[FILE]} diffFor={() => DIFF} />);
    const diffs = screen.getByTestId('changed-files-diffs');
    selectAll(diffs.querySelector<HTMLElement>('[data-file-path]')!);
    fireEvent.mouseUp(diffs);
    expect(screen.queryByTestId('selection-comment-button')).toBeNull();
    expect(screen.queryByTestId('selection-comment-popover')).toBeNull();
  });

  it('offers a comment on a selection with onComment', async () => {
    const onComment = vi.fn(() => Promise.resolve());
    render(() => <ChangedFilesPanel files={[FILE]} diffFor={() => DIFF} onComment={onComment} />);
    const diffs = screen.getByTestId('changed-files-diffs');
    selectAll(diffs.querySelector<HTMLElement>('[data-file-path]')!);
    fireEvent.mouseUp(diffs);
    expect(await screen.findByTestId('selection-comment-button')).toBeTruthy();
  });

  it('says nothing about filters when there are no files at all', () => {
    render(() => <ChangedFilesPanel files={[]} diffFor={() => ''} />);
    expect(screen.queryByText('No files match the current filters.')).toBeNull();
  });
});
