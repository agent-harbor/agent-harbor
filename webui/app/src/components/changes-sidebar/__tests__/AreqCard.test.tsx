/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { cleanup, fireEvent, render, screen, waitFor } from '@solidjs/testing-library';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { AreqCard } from '../AreqCard';
import { createMockChangesApi, type MockChangesOptions } from '../../../stand-ins/changes';

/** A client without the action service: the card's AREQ methods (the fallback path). */
function setup(extra: { onComment?: boolean } = {}) {
  const api = createMockChangesApi({ actions: false });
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

/** With the action service (specs/UI-Actions-On-Session-Files.md UIA-AREQ12). */
function setupActions(actions: MockChangesOptions['actions'] = {}) {
  const api = createMockChangesApi({ actions });
  const areq = api.state.areqs.find(a => a.stage === 'proposed')!;
  const approve = vi.spyOn(api, 'approveAreq');
  const onChanged = vi.fn(() => Promise.resolve());
  render(() => <AreqCard areq={areq} api={api} onChanged={onChanged} />);
  return { api, areq, approve, onChanged };
}

describe('AreqCard through the UI action service (UIA-AREQ12)', () => {
  afterEach(() => {
    vi.restoreAllMocks();
    cleanup();
  });

  it('approves as an action with the card as read as the expected value', async () => {
    const { api, areq, approve, onChanged } = setupActions();
    fireEvent.click(screen.getByTestId('areq-approve-' + areq.key));
    await waitFor(() => expect(onChanged).toHaveBeenCalled());
    expect(approve).not.toHaveBeenCalled();
    const { request, outcome } = api.actions!.log[0]!;
    expect(request.action).toEqual({
      kind: 'areq.approve',
      key: areq.key,
      expect: { stage: 'proposed', title: areq.title, text: areq.text },
    });
    expect(outcome.state).toBe('applied');
    expect(api.state.areqs.find(a => a.key === areq.key)?.approval?.landing?.via).toBe('session');
    expect(api.actions!.notifications[0]).toContain('the operator approved AREQ');
  });

  it('a card the agent reworded since is a conflict: it shows the card as it is, nothing approved', async () => {
    const probe = createMockChangesApi();
    const key = probe.state.areqs.find(a => a.stage === 'proposed')!.key;
    const { api, areq, onChanged } = setupActions({
      areqDrift: { [key]: { text: 'The agent’s rewording of the card.' } },
    });
    fireEvent.click(screen.getByTestId('areq-approve-' + areq.key));
    const failure = await screen.findByTestId('areq-failure-' + areq.key);
    expect(failure.textContent).toContain('was reworded since you read it');
    expect(api.state.areqs.find(a => a.key === areq.key)?.stage).toBe('proposed');
    expect(screen.getByTestId('areq-excerpt-' + areq.key).textContent).toContain(
      'The agent’s rewording of the card.',
    );
    expect(onChanged).not.toHaveBeenCalled();
    // Approving again approves what is there now.
    fireEvent.click(screen.getByTestId('areq-approve-' + areq.key));
    await waitFor(() => expect(onChanged).toHaveBeenCalled());
    expect(api.state.areqs.find(a => a.key === areq.key)?.stage).toBe('approved');
  });

  it('an unreachable session changes nothing and says so; a retry keeps the key', async () => {
    const probe = createMockChangesApi();
    const key = probe.state.areqs.find(a => a.stage === 'proposed')!.key;
    const { api, areq } = setupActions({ unreachable: [key] });
    fireEvent.click(screen.getByTestId('areq-reject-' + areq.key));
    const failure = await screen.findByTestId('areq-failure-' + areq.key);
    expect(failure.textContent).toContain('cannot be reached');
    expect(api.state.areqs.find(a => a.key === areq.key)?.stage).toBe('proposed');
    fireEvent.click(screen.getByTestId('areq-reject-' + areq.key));
    await waitFor(() => expect(api.actions!.log).toHaveLength(2));
    const [first, second] = api.actions!.log;
    expect(second!.request.idempotencyKey).toBe(first!.request.idempotencyKey);
  });

  it('an inline edit is a reword action', async () => {
    const { api, areq } = setupActions();
    fireEvent.click(screen.getByTestId('areq-title-' + areq.key));
    const input = screen.getByTestId('areq-title-editor-' + areq.key) as HTMLInputElement;
    input.value = 'A sharper title';
    fireEvent.keyDown(input, { key: 'Enter' });
    await waitFor(() => expect(api.actions!.log).toHaveLength(1));
    expect(api.actions!.log[0]!.request.action).toMatchObject({
      kind: 'areq.reword',
      patch: { title: 'A sharper title' },
    });
    expect(api.state.areqs.find(a => a.key === areq.key)?.title).toBe('A sharper title');
  });
});
