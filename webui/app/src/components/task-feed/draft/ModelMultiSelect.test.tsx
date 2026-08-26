/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { cleanup, fireEvent, render, screen } from '@solidjs/testing-library';
import { createSignal } from 'solid-js';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { type AgentSelection, ModelMultiSelect } from './ModelMultiSelect';

const exactSelection = (model: string, instances: number): AgentSelection[] => [
  { model, instances },
];

describe('ModelMultiSelect public count controls', () => {
  afterEach(() => {
    cleanup();
  });

  it('propagates dropdown increment and decrement exactly once without badge-only state', () => {
    const [selectedModels, setSelectedModels] = createSignal<AgentSelection[]>([]);
    const observedSelections: AgentSelection[][] = [];
    const onSelectionChange = vi.fn((selections: AgentSelection[]) => {
      observedSelections.push(selections);
      setSelectedModels(selections);
    });

    render(() => (
      <ModelMultiSelect
        availableModels={['Codex latest']}
        selectedModels={selectedModels()}
        onSelectionChange={onSelectionChange}
        testId="model-selector"
      />
    ));

    const selector = screen.getByTestId('model-selector');
    const dropdownAction = (action: 'increase' | 'decrease') =>
      selector.querySelector<HTMLButtonElement>(
        `.ts-dropdown button[data-model-action="${action}"][data-value="Codex latest"]`,
      );
    const badge = () => selector.querySelector('.ts-control .model-badge');

    expect(onSelectionChange).not.toHaveBeenCalled();
    expect(badge()).toBeNull();
    expect(dropdownAction('decrease')).toBeDisabled();

    fireEvent.click(dropdownAction('increase')!);
    expect(onSelectionChange).toHaveBeenCalledTimes(1);
    expect(observedSelections.at(-1)).toEqual(exactSelection('Codex latest', 1));
    expect(selectedModels()).toEqual(exactSelection('Codex latest', 1));
    expect(badge()?.querySelector('.model-label')?.textContent).toBe('Codex latest');
    expect(badge()?.querySelector('.count-badge')?.textContent).toBe('×1');

    // The selected option remains in the public dropdown so decrementing to
    // zero is possible without relying on the badge's private DOM state.
    expect(dropdownAction('decrease')).not.toBeNull();
    expect(dropdownAction('decrease')).toBeVisible();
    fireEvent.click(dropdownAction('decrease')!);
    expect(onSelectionChange).toHaveBeenCalledTimes(2);
    expect(observedSelections.at(-1)).toEqual([]);
    expect(selectedModels()).toEqual([]);
    expect(badge()).toBeNull();
  });

  it('preserves badge cardinality and reports removal once', () => {
    const [selectedModels, setSelectedModels] = createSignal<AgentSelection[]>(
      exactSelection('Codex latest', 1),
    );
    const onSelectionChange = vi.fn((selections: AgentSelection[]) => {
      setSelectedModels(selections);
    });

    render(() => (
      <ModelMultiSelect
        availableModels={['Codex latest']}
        selectedModels={selectedModels()}
        onSelectionChange={onSelectionChange}
        testId="model-selector"
      />
    ));

    const selector = screen.getByTestId('model-selector');
    const badgeAction = (action: 'increase' | 'decrease' | 'remove') =>
      selector.querySelector<HTMLButtonElement>(
        `.ts-control button[data-badge-action="${action}"][data-value="Codex latest"]`,
      );

    fireEvent.click(badgeAction('increase')!);
    expect(onSelectionChange).toHaveBeenCalledTimes(1);
    expect(selectedModels()).toEqual(exactSelection('Codex latest', 2));

    fireEvent.click(badgeAction('decrease')!);
    expect(onSelectionChange).toHaveBeenCalledTimes(2);
    expect(selectedModels()).toEqual(exactSelection('Codex latest', 1));

    fireEvent.click(badgeAction('decrease')!);
    expect(onSelectionChange).toHaveBeenCalledTimes(2);
    expect(selectedModels()).toEqual(exactSelection('Codex latest', 1));

    fireEvent.click(badgeAction('remove')!);
    expect(onSelectionChange).toHaveBeenCalledTimes(3);
    expect(onSelectionChange).toHaveBeenLastCalledWith([]);
    expect(selectedModels()).toEqual([]);
    expect(selector.querySelector('.ts-control .model-badge')).toBeNull();
  });
});
