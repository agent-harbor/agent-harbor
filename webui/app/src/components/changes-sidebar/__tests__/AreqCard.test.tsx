/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { cleanup, fireEvent, render, screen, waitFor } from '@solidjs/testing-library';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { AreqCard } from '../AreqCard';
import { createMockChangesApi } from '../../../stand-ins/changes';

function setup(extra: { onComment?: boolean } = {}) {
  const api = createMockChangesApi();
  const areq = api.state.areqs.find(a => a.stage === 'proposed')!;
  const reword = vi.spyOn(api, 'rewordAreq');
  const approve = vi.spyOn(api, 'approveAreq');
  render(() => (
    <AreqCard
      areq={areq}
      api={api}
      {...(extra.onComment ? { onComment: () => Promise.resolve() } : {})}
    />
  ));
  return { api, areq, reword, approve };
}

function selectAll(el: HTMLElement): void {
  const range = document.createRange();
  range.selectNodeContents(el);
  const selection = window.getSelection()!;
  selection.removeAllRanges();
  selection.addRange(range);
}

describe('AreqCard', () => {
  afterEach(() => {
    vi.restoreAllMocks();
    window.getSelection()?.removeAllRanges();
    cleanup();
  });

  it('offers no comment on a selection without onComment', () => {
    const { areq } = setup();
    const excerpt = screen.getByTestId('areq-excerpt-' + areq.key);
    selectAll(excerpt);
    fireEvent.mouseUp(excerpt);
    expect(screen.queryByTestId('selection-comment-button')).toBeNull();
  });

  it('offers a comment on a selection with onComment', async () => {
    const { areq } = setup({ onComment: true });
    const excerpt = screen.getByTestId('areq-excerpt-' + areq.key);
    selectAll(excerpt);
    fireEvent.mouseUp(excerpt);
    expect(await screen.findByTestId('selection-comment-button')).toBeTruthy();
  });

  it('does not save when the window loses focus', () => {
    const { areq, reword } = setup();
    fireEvent.click(screen.getByTestId('areq-title-' + areq.key));
    const input = screen.getByTestId('areq-title-editor-' + areq.key) as HTMLInputElement;
    input.value = 'Draft in progress';
    vi.spyOn(document, 'hasFocus').mockReturnValue(false);
    fireEvent.blur(input);
    expect(reword).not.toHaveBeenCalled();
    expect(screen.getByTestId('areq-title-editor-' + areq.key)).toBeTruthy();
  });

  it('does not save when focus moves to Approve, and the click approves', async () => {
    const { areq, reword, approve } = setup();
    fireEvent.click(screen.getByTestId('areq-title-' + areq.key));
    const input = screen.getByTestId('areq-title-editor-' + areq.key) as HTMLInputElement;
    input.value = 'Draft in progress';
    input.focus();
    const button = screen.getByTestId('areq-approve-' + areq.key) as HTMLButtonElement;
    fireEvent.blur(input, { relatedTarget: button });
    expect(reword).not.toHaveBeenCalled();
    expect(button.disabled).toBe(false);
    fireEvent.click(button);
    await waitFor(() => expect(approve).toHaveBeenCalledWith(areq.key));
    expect(reword).not.toHaveBeenCalled();
  });

  it('saves when focus leaves the field for elsewhere in the page', async () => {
    const { areq, reword } = setup();
    fireEvent.click(screen.getByTestId('areq-title-' + areq.key));
    const input = screen.getByTestId('areq-title-editor-' + areq.key) as HTMLInputElement;
    input.value = 'A new title';
    input.focus();
    fireEvent.blur(input, { relatedTarget: document.body });
    await waitFor(() => expect(reword).toHaveBeenCalledWith(areq.key, { title: 'A new title' }));
  });

  it('ignores Enter while an IME composition is in progress', () => {
    const { areq, reword } = setup();
    fireEvent.click(screen.getByTestId('areq-title-' + areq.key));
    const input = screen.getByTestId('areq-title-editor-' + areq.key) as HTMLInputElement;
    input.value = '変換中';
    fireEvent.keyDown(input, { key: 'Enter', isComposing: true });
    expect(reword).not.toHaveBeenCalled();
    fireEvent.keyDown(input, { key: 'Enter' });
    expect(reword).toHaveBeenCalledWith(areq.key, { title: '変換中' });
  });
});
