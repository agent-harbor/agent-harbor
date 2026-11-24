/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { cleanup, fireEvent, render, screen, within } from '@solidjs/testing-library';
import { createSignal } from 'solid-js';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { TomSelectComponent } from '@agent-harbor/webui-shared/components/common/TomSelect';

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

describe('TomSelectComponent option-table stability', () => {
  afterEach(() => {
    cleanup();
  });

  it('does not rebuild the option table on an unrelated re-render', () => {
    // `DraftCardVM` rebuilds ALL of its view props whenever any single draft
    // field changes, so the draft card re-publishes an identical option list on
    // every keystroke elsewhere in the card. Rebuilding TomSelect's option
    // table is destructive — `clearOptions()` + re-add replaces the whole
    // dropdown DOM, which closes an open popup and discards the user's typed
    // query — so an identical list must not reach that code path.
    const [unrelated, setUnrelated] = createSignal('initial');

    render(() => (
      <TomSelectComponent
        id="repository-stability-test"
        // A fresh array of fresh objects on every read, exactly as a recomputed
        // parent memo produces. The CONTENT never changes.
        items={[...repositories, { id: 'repo-two', name: 'Repository two' }].map(repository => ({
          ...repository,
        }))}
        selectedItem={noRepository}
        onSelect={() => {}}
        // Reads the unrelated signal, so this projection is genuinely
        // re-evaluated when it changes — while still yielding the same text.
        getDisplayText={repository => `${repository.name}${unrelated() === '' ? '!' : ''}`}
        getKey={repository => repository.id}
        placeholder="Repository"
      />
    ));

    const toggle = screen.getByRole('button', { name: 'Toggle Repository options' });
    fireEvent.click(toggle);
    expect(toggle).toHaveAttribute('aria-expanded', 'true');

    const listbox = screen.getByRole('listbox');
    const optionBefore = within(listbox).getByRole('option', { name: 'Repository two' });

    // An unrelated state change re-runs the parent projection and hands the
    // component a brand-new (but equal) option list.
    setUnrelated('changed');

    // Still open, and the very same DOM node — proof the table was not rebuilt.
    expect(toggle).toHaveAttribute('aria-expanded', 'true');
    const optionAfter = within(screen.getByRole('listbox')).getByRole('option', {
      name: 'Repository two',
    });
    expect(optionAfter).toBe(optionBefore);
  });

  it('applies a genuine option-list change', () => {
    const [items, setItems] = createSignal<Repository[]>([repositoryOne]);

    render(() => (
      <TomSelectComponent
        id="repository-change-test"
        items={items()}
        selectedItem={null}
        onSelect={() => {}}
        getDisplayText={repository => repository.name}
        getKey={repository => repository.id}
        placeholder="Repository"
      />
    ));

    const toggle = screen.getByRole('button', { name: 'Toggle Repository options' });
    fireEvent.click(toggle);
    let listbox = screen.getByRole('listbox');
    expect(within(listbox).queryByRole('option', { name: 'Repository two' })).toBeNull();

    setItems([repositoryOne, { id: 'repo-two', name: 'Repository two' }]);

    listbox = screen.getByRole('listbox');
    expect(within(listbox).getByRole('option', { name: 'Repository two' })).toBeInTheDocument();
  });
});

describe('TomSelectComponent fuzzy search', () => {
  afterEach(() => {
    cleanup();
  });

  const searchableItems = [
    { id: 'main', name: 'main' },
    { id: 'develop', name: 'develop' },
    { id: 'feature/new-ui', name: 'feature/new-ui' },
  ];

  const renderSearchable = () =>
    render(() => (
      <TomSelectComponent
        id="branch-search-test"
        items={searchableItems}
        selectedItem={null}
        onSelect={() => {}}
        getDisplayText={item => item.name}
        getKey={item => item.id}
        getSearchTokens={item => [item.name.replace(/[^a-z0-9]/gi, '')]}
        placeholder="Branch"
      />
    ));

  /**
   * Regression test for a scorer that never filtered.
   *
   * TOM Select 2 passes the custom `score` callback the raw query STRING. The
   * component read it as `{ query }`, so the query was always `''` and the
   * scorer returned a constant 1 for every option — sifter keeps everything
   * scoring above 0, so the dropdown showed the whole list regardless of what
   * was typed. The PRD requires a real "Dropdown with fuzzy search".
   */
  it('narrows the dropdown to options matching the typed query', () => {
    renderSearchable();

    const toggle = screen.getByRole('button', { name: 'Toggle Branch options' });
    fireEvent.click(toggle);

    const input = document.querySelector<HTMLInputElement>('.ts-control input');
    expect(input).not.toBeNull();

    // Drive the component's own scorer directly. TOM Select debounces its
    // `input` handler behind a timer, so exercising the setting is both the
    // deterministic and the precise way to pin the contract.
    const instance = (
      document.querySelector('select') as HTMLSelectElement & {
        tomselect?: {
          settings: { score?: (query: string) => (option: Record<string, unknown>) => number };
        };
      }
    ).tomselect;
    expect(instance).toBeDefined();

    const scoreFor = instance!.settings.score!('feat');
    expect(scoreFor({ text: 'feature/new-ui', searchTokens: 'featurenewui' })).toBeGreaterThan(0);
    expect(scoreFor({ text: 'develop', searchTokens: 'develop' })).toBe(0);
    expect(scoreFor({ text: 'main', searchTokens: 'main' })).toBe(0);

    // An empty query keeps every option, so opening the dropdown untouched
    // still lists the whole set.
    const scoreForEmpty = instance!.settings.score!('');
    expect(scoreForEmpty({ text: 'develop', searchTokens: 'develop' })).toBeGreaterThan(0);
  });

  it('matches through explicit search tokens as well as the label', () => {
    render(() => (
      <TomSelectComponent
        id="repo-token-search-test"
        items={[{ id: 'repo-core', name: 'agent-harbor-core' }]}
        selectedItem={null}
        onSelect={() => {}}
        getDisplayText={item => item.name}
        getKey={item => item.id}
        getSearchTokens={() => ['awcore']}
        placeholder="Repository"
      />
    ));

    const instance = (
      document.querySelector('select') as HTMLSelectElement & {
        tomselect?: {
          settings: { score?: (query: string) => (option: Record<string, unknown>) => number };
        };
      }
    ).tomselect;

    const scoreFor = instance!.settings.score!('awcore');
    expect(scoreFor({ text: 'agent-harbor-core', searchTokens: 'awcore' })).toBeGreaterThan(0);
    expect(scoreFor({ text: 'agent-harbor-webui', searchTokens: 'agentharborwebui' })).toBe(0);
  });
});
