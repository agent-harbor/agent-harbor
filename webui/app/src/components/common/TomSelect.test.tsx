/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { cleanup, fireEvent, render, screen, within } from '@solidjs/testing-library';
import { createSignal } from 'solid-js';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { TomSelectComponent } from './TomSelect';

type Repository = {
  id: string;
  name: string;
};

const repositoryOne: Repository = { id: 'repo-one', name: 'Repository one' };
const noRepository: Repository = {
  id: '__no_repository__',
  name: 'No repository',
};
const repositories: Repository[] = [repositoryOne, noRepository];

describe('TomSelectComponent public dropdown toggle', () => {
  afterEach(() => {
    cleanup();
  });

  it('opens, selects, and closes through named public controls', () => {
    const [selected, setSelected] = createSignal<Repository | null>(noRepository);
    const onSelect = vi.fn((repository: Repository | null) => setSelected(repository));

    render(() => (
      <TomSelectComponent
        id="repository-test"
        items={repositories}
        selectedItem={selected()}
        onSelect={onSelect}
        getDisplayText={repository => repository.name}
        getKey={repository => repository.id}
        placeholder="Repository"
      />
    ));

    const toggle = screen.getByRole('button', {
      name: 'Toggle Repository options',
    });
    expect(toggle).toBeEnabled();
    expect(toggle).toHaveAttribute('aria-expanded', 'false');
    expect(toggle).toHaveAttribute('aria-haspopup', 'listbox');
    const controlledId = toggle.getAttribute('aria-controls');
    expect(controlledId).toBeTruthy();
    expect(document.getElementById(controlledId!)).toHaveAttribute('role', 'listbox');

    fireEvent.click(toggle);
    expect(toggle).toHaveAttribute('aria-expanded', 'true');

    const listbox = screen.getByRole('listbox');
    const repositoryOption = within(listbox).getByRole('option', {
      name: 'Repository one',
    });
    fireEvent.click(repositoryOption);

    expect(onSelect).toHaveBeenCalledTimes(1);
    expect(onSelect).toHaveBeenLastCalledWith(repositoryOne);
    expect(selected()).toEqual(repositoryOne);
    expect(toggle).toHaveAttribute('aria-expanded', 'false');
  });

  it('supports toggle, ArrowDown, and Escape without changing selection', () => {
    const onSelect = vi.fn();

    render(() => (
      <TomSelectComponent
        id="repository-keyboard-test"
        items={repositories}
        selectedItem={noRepository}
        onSelect={onSelect}
        getDisplayText={repository => repository.name}
        getKey={repository => repository.id}
        placeholder="Repository"
      />
    ));

    const toggle = screen.getByRole('button', {
      name: 'Toggle Repository options',
    });
    expect(toggle).toBeEnabled();

    fireEvent.keyDown(toggle, { key: 'ArrowDown' });
    expect(toggle).toHaveAttribute('aria-expanded', 'true');

    fireEvent.keyDown(toggle, { key: 'Escape' });
    expect(toggle).toHaveAttribute('aria-expanded', 'false');

    fireEvent.keyDown(toggle, { key: 'ArrowDown' });
    expect(toggle).toHaveAttribute('aria-expanded', 'true');
    fireEvent.keyDown(toggle, { key: 'Tab' });
    expect(toggle).toHaveAttribute('aria-expanded', 'false');

    fireEvent.click(toggle);
    expect(toggle).toHaveAttribute('aria-expanded', 'true');
    fireEvent.click(toggle);
    expect(toggle).toHaveAttribute('aria-expanded', 'false');
    expect(onSelect).not.toHaveBeenCalled();
  });
});
