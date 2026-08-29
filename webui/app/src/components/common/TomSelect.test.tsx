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

  it('supports toggle, ArrowDown, Escape, and Tab without changing selection', () => {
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

  it('assigns a document-unique listbox to each reused select id', () => {
    render(() => (
      <div>
        <TomSelectComponent
          id="repository-select"
          items={repositories}
          selectedItem={noRepository}
          onSelect={() => {}}
          getDisplayText={repository => repository.name}
          getKey={repository => repository.id}
          placeholder="Repository one"
        />
        <TomSelectComponent
          id="repository-select"
          items={repositories}
          selectedItem={noRepository}
          onSelect={() => {}}
          getDisplayText={repository => repository.name}
          getKey={repository => repository.id}
          placeholder="Repository two"
        />
      </div>
    ));

    const first = screen.getByRole('button', { name: 'Toggle Repository one options' });
    const second = screen.getByRole('button', { name: 'Toggle Repository two options' });
    const firstControls = first.getAttribute('aria-controls');
    const secondControls = second.getAttribute('aria-controls');

    expect(firstControls).toBeTruthy();
    expect(secondControls).toBeTruthy();
    expect(firstControls).not.toBe(secondControls);
    expect(document.querySelectorAll(`#${CSS.escape(firstControls!)}`)).toHaveLength(1);
    expect(document.querySelectorAll(`#${CSS.escape(secondControls!)}`)).toHaveLength(1);
  });

  it('does not erase current options when opening updates accessibility state', () => {
    const [parentRevision, setParentRevision] = createSignal(0);

    render(() => (
      <TomSelectComponent
        id="repository-current-options-test"
        items={parentRevision() >= 0 ? repositories : []}
        selectedItem={parentRevision() >= 0 ? noRepository : null}
        onSelect={() => {}}
        getDisplayText={repository => repository.name}
        getKey={repository => repository.id}
        placeholder="Repository"
      />
    ));

    const select = document.querySelector<HTMLSelectElement>('#repository-current-options-test')!;
    const instance = (
      select as HTMLSelectElement & {
        tomselect: {
          addOption: (option: { value: string; text: string }) => void;
          clearOptions: () => void;
          getOption: (value: string) => HTMLElement | null;
          open: () => void;
          refreshOptions: (triggerDropdown?: boolean) => void;
        };
      }
    ).tomselect;

    instance.clearOptions();
    instance.addOption({ value: 'current-repository', text: 'Current repository' });
    instance.refreshOptions(false);
    instance.open();
    setParentRevision(1);

    expect(instance.getOption('current-repository')).toHaveTextContent('Current repository');
    expect(screen.getByRole('button', { name: 'Toggle Repository options' })).toHaveAttribute(
      'aria-expanded',
      'true',
    );
  });

  it('preserves typed option identity for asynchronously injected selections', () => {
    const onSelect = vi.fn<(repository: Repository | null) => void>();

    render(() => (
      <TomSelectComponent
        id="repository-injected-option-test"
        items={repositories}
        selectedItem={noRepository}
        onSelect={onSelect}
        getDisplayText={repository => repository.name}
        getKey={repository => repository.id}
        placeholder="Repository"
      />
    ));

    const select = document.querySelector<HTMLSelectElement>('#repository-injected-option-test')!;
    const instance = (
      select as HTMLSelectElement & {
        tomselect: {
          options: Record<string, { item?: Repository }>;
          addOption: (option: { value: string; text: string; item: Repository }) => void;
          getOption: (value: string) => HTMLElement | null;
          open: () => void;
          refreshOptions: (triggerDropdown?: boolean) => void;
        };
      }
    ).tomselect;

    expect(instance.options[repositoryOne.id]?.item).toBe(repositoryOne);

    const injectedRepository: Repository = {
      id: 'repo-async',
      name: 'Asynchronously loaded repository',
    };
    instance.addOption({
      value: injectedRepository.id,
      text: injectedRepository.name,
      item: injectedRepository,
    });
    instance.refreshOptions(false);
    instance.open();

    fireEvent.click(instance.getOption(injectedRepository.id)!);

    expect(onSelect).toHaveBeenCalledTimes(1);
    expect(onSelect).toHaveBeenLastCalledWith(injectedRepository);
    expect(onSelect).not.toHaveBeenCalledWith(null);
  });
});
