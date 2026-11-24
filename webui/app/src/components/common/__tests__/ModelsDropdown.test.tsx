/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { cleanup, fireEvent, render, screen, within } from '@solidjs/testing-library';
import { createSignal } from 'solid-js';
import { afterEach, describe, expect, it, vi } from 'vitest';

import {
  ModelsDropdown,
  modelChoiceLabel,
  type ModelEntry,
} from '@agent-harbor/webui-shared/components/common/ModelsDropdown';

describe('ModelsDropdown, the one agent picker', () => {
  afterEach(() => cleanup());

  it('names a model by its display name, the value in the tooltip', () => {
    expect(modelChoiceLabel('Claude opus 4 6')).toBe('Opus 4.6');
    expect(modelChoiceLabel('claude-opus-4-6')).toBe('Opus 4.6');
    expect(modelChoiceLabel('Claude Opus 4.6')).toBe('Opus 4.6');
    expect(modelChoiceLabel('⚔ Claude Sonnet 4.6')).toBe('Sonnet 4.6');

    render(() => (
      <ModelsDropdown
        compact
        testId="model-selector"
        availableModels={['Claude opus 4 6']}
        selectedModels={[{ model: 'Claude opus 4 6', count: 1 }]}
      />
    ));
    const name = screen.getByText('Opus 4.6');
    expect(name.getAttribute('title')).toBe('Claude opus 4 6');
    expect(screen.getByTestId('model-selector')).toBeTruthy();
  });

  it('steps a chip with its 24 px − and + and follows the parent', () => {
    const [selected, setSelected] = createSignal<ModelEntry[]>([
      { model: 'Claude opus 4 6', count: 1 },
    ]);
    const onSelectionChange = vi.fn((entries: ModelEntry[]) => setSelected(entries));
    render(() => (
      <ModelsDropdown
        availableModels={['Claude opus 4 6', 'Claude sonnet 4 6']}
        selectedModels={selected()}
        onSelectionChange={onSelectionChange}
      />
    ));
    const more = screen.getByRole('button', { name: 'More Opus 4.6 agents' });
    expect(more.classList.contains('h-6')).toBe(true);
    expect(more.classList.contains('w-6')).toBe(true);
    fireEvent.click(more);
    expect(onSelectionChange).toHaveBeenLastCalledWith([{ model: 'Claude opus 4 6', count: 2 }]);

    // A selection the parent changes elsewhere replaces the shown one.
    setSelected([{ model: 'Claude sonnet 4 6', count: 3 }]);
    expect(screen.getByText('Sonnet 4.6')).toBeTruthy();
    expect(screen.queryByText('Opus 4.6')).toBeNull();
  });

  it("names the list rows' − and + like the chip's, by the display name", () => {
    const onSelectionChange = vi.fn();
    render(() => (
      <ModelsDropdown
        availableModels={['Claude opus 4 6', 'Claude sonnet 4 6']}
        selectedModels={[{ model: 'Claude opus 4 6', count: 1 }]}
        onSelectionChange={onSelectionChange}
      />
    ));
    const chips = screen.getByRole('group', { name: 'Selected models' });
    expect(within(chips).getByRole('button', { name: 'Fewer Opus 4.6 agents' })).toBeTruthy();
    expect(within(chips).getByRole('button', { name: 'More Opus 4.6 agents' })).toBeTruthy();

    fireEvent.click(screen.getByRole('button', { name: 'Open model list' }));
    const list = screen.getByRole('listbox');
    for (const name of ['Opus 4.6', 'Sonnet 4.6']) {
      expect(within(list).getByRole('button', { name: `Fewer ${name} agents` })).toBeTruthy();
      expect(within(list).getByRole('button', { name: `More ${name} agents` })).toBeTruthy();
    }
    fireEvent.click(within(list).getByRole('button', { name: 'More Sonnet 4.6 agents' }));
    expect(onSelectionChange).toHaveBeenLastCalledWith([
      { model: 'Claude opus 4 6', count: 1 },
      { model: 'Claude sonnet 4 6', count: 1 },
    ]);
  });
});
