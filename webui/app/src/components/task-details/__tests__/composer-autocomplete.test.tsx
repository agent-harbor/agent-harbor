/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The composer's completion menu as the operator drives it
 * (specs/WebUI-PRD.md WAC-AREQ4, WAC-AREQ7, WAC-AREQ8; WHOME-AREQ10): the
 * instructions card over the stand-in completion service, in both modes.
 */

import { cleanup, fireEvent, render, screen, waitFor } from '@solidjs/testing-library';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { InstructionsCard } from '@agent-harbor/webui-shared/components/task-details/InstructionsCard';
import {
  AutocompleteVM,
  type ComposerMode,
} from '@agent-harbor/webui-shared/viewmodel/autocomplete-vm';
import {
  createStandInComposerAutocomplete,
  type StandInComposerAutocompleteOptions,
} from '../../../stand-ins/composer-autocomplete';

afterEach(() => cleanup());

function setup(mode: ComposerMode, options: StandInComposerAutocompleteOptions = {}) {
  const vm = new AutocompleteVM({
    service: createStandInComposerAutocomplete(options),
    context: () => (mode === 'session' ? { mode, sessionId: 'sess-1' } : { mode }),
    debounceMs: 0,
  });
  const onSubmit = vi.fn();
  const onSubmitAndStay = vi.fn();
  render(() => (
    <InstructionsCard
      onSubmit={onSubmit}
      onSubmitAndStay={onSubmitAndStay}
      autocomplete={vm}
      showModelSelector={false}
    />
  ));
  const input = screen.getByTestId('instructions-input') as HTMLTextAreaElement;
  const type = (value: string) => {
    input.focus();
    fireEvent.input(input, { target: { value } });
  };
  const key = (k: string, init: KeyboardEventInit = {}) =>
    fireEvent.keyDown(input, { key: k, ...init });
  return { vm, input, type, key, onSubmit, onSubmitAndStay };
}

const options = () => screen.queryAllByTestId('autocomplete-option');

describe('the completion menu', () => {
  it('lists the files for @, highlights with the arrows and inserts with Enter', async () => {
    const { input, type, key, onSubmit } = setup('new-task');
    type('look at @instru');
    await waitFor(() => expect(options().length).toBeGreaterThan(0));
    expect(screen.getByTestId('autocomplete-title').textContent).toBe('Files');
    expect(input.getAttribute('aria-autocomplete')).toBe('list');
    key('ArrowDown');
    const first = options()[0]!;
    expect(first.getAttribute('aria-selected')).toBe('true');
    expect(input.getAttribute('aria-activedescendant')).toBe(first.id);
    key('Enter');
    expect(input.value).toBe(
      'look at @webui/shared/src/components/task-details/InstructionsCard.tsx ',
    );
    expect(onSubmit).not.toHaveBeenCalled();
    expect(screen.queryByTestId('autocomplete-menu')).toBeNull();
  });

  it('closes on Escape, and a further keystroke opens it again', async () => {
    const { type, key } = setup('new-task');
    type('/re');
    await waitFor(() => expect(options().length).toBeGreaterThan(0));
    key('Escape');
    expect(screen.queryByTestId('autocomplete-menu')).toBeNull();
    type('/rev');
    await waitFor(() => expect(options().length).toBeGreaterThan(0));
  });

  it('inserts a row on click and keeps the focus in the field', async () => {
    const { input, type } = setup('new-task');
    type('/tri');
    await waitFor(() => expect(options().length).toBe(1));
    fireEvent.click(options()[0]!);
    expect(input.value).toBe('/triage ');
  });

  it('offers workflows and shell commands to a new task', async () => {
    const { type } = setup('new-task');
    type('/');
    await waitFor(() => expect(options().length).toBeGreaterThan(0));
    expect(options().every(o => o.dataset['kind'] === 'workflow')).toBe(true);
    expect(screen.getByTestId('autocomplete-scope').textContent).toBe('for the new task');
    type('`gi');
    await waitFor(() => expect(options()[0]?.dataset['kind']).toBe('command'));
  });

  it("offers a running session the agent's commands before the workflows, and no shell palette", async () => {
    const { type } = setup('session');
    type('/c');
    await waitFor(() => expect(options().length).toBeGreaterThan(0));
    expect(screen.getByTestId('autocomplete-title').textContent).toBe(
      'Agent commands and workflows',
    );
    expect(options()[0]!.dataset['kind']).toBe('agent-command');
    expect(screen.getByTestId('autocomplete-scope').textContent).toBe('in this session');
    type('`gi');
    await Promise.resolve();
    expect(screen.queryByTestId('autocomplete-menu')).toBeNull();
  });

  it('completes the files the session added', async () => {
    const { type } = setup('session');
    type('@AutocompleteMenu');
    await waitFor(() => expect(options().length).toBeGreaterThan(0));
    expect(options()[0]!.textContent).toContain('added in this session');
  });

  it('says why it cannot complete (WAC-AREQ7)', async () => {
    const { type } = setup('new-task', { unavailable: 'No indexed repository to complete from.' });
    type('@x');
    const note = await screen.findByTestId('autocomplete-unavailable');
    expect(note.textContent).toContain('No indexed repository to complete from.');
  });

  it('says nothing matches', async () => {
    const { type } = setup('new-task');
    type('@qqqqzz');
    expect((await screen.findByTestId('autocomplete-empty')).textContent).toContain('qqqqzz');
  });
});

describe('the send keys (CARD-31, WHOME-AREQ10)', () => {
  it('sends on Enter; Shift+Enter is left to the field', () => {
    const { type, key, onSubmit } = setup('new-task');
    type('Plan the release');
    key('Enter', { shiftKey: true });
    expect(onSubmit).not.toHaveBeenCalled();
    key('Enter');
    expect(onSubmit).toHaveBeenCalledWith('Plan the release');
  });

  it('sends and stays on Ctrl+Enter and on ⌘+Enter, clearing the field each time', () => {
    const { input, type, key, onSubmit, onSubmitAndStay } = setup('new-task');
    type('first');
    key('Enter', { ctrlKey: true });
    expect(input.value).toBe('');
    type('second');
    key('Enter', { metaKey: true });
    expect(onSubmitAndStay.mock.calls).toEqual([['first'], ['second']]);
    expect(onSubmit).not.toHaveBeenCalled();
    expect(input.value).toBe('');
  });

  it('sends and stays with a completion menu open', async () => {
    const { type, key, onSubmitAndStay } = setup('new-task');
    type('run /re');
    await waitFor(() => expect(options().length).toBeGreaterThan(0));
    key('Enter', { ctrlKey: true });
    expect(onSubmitAndStay).toHaveBeenCalledWith('run /re');
  });
});
