/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * WPAR-AREQ4 / ACCP-AREQ2 — the Account rows of the launch dialog and the web
 * account picker they open.
 *
 * Drives the real `LaunchOptionsModal` and `AccountPickerDialog` in jsdom. The
 * only double is the picker's source (`LaunchAccountSource.load`), which stands
 * for `GET /api/v1/account-picker`: that endpoint is the server's, so the
 * test hands the component the contract-typed answer the spec shows and
 * asserts what the component does with it (rows, keys, disabled reasons, what
 * Apply carries). The endpoint itself and the real browser are covered by the
 * Rust handler tests and the Playwright spec status-row-parity-launch-account.
 */

import { describe, it, expect, afterEach, vi } from 'vitest';
import { render, screen, cleanup, fireEvent, waitFor } from '@solidjs/testing-library';
import type { AccountPickerItems } from '@agent-harbor/rest-client';
import {
  LaunchOptionsModal,
  accountRowLabels,
  type LaunchAccountSource,
  type LaunchOptions,
} from '@agent-harbor/webui-shared/components/task-feed/draft/LaunchOptionsModal';

const ITEMS: AccountPickerItems = {
  agent: 'claude',
  pinned: false,
  strategies: [
    {
      name: 'balanced',
      title: 'Balanced (default)',
      description: 'Scored selection',
      default: true,
    },
    {
      name: 'highest-limit',
      title: 'Highest limit',
      description: 'The account with the most headroom first',
      default: false,
    },
  ],
  accounts: [
    {
      account: 'work',
      plan: 'Claude Max 20x',
      authMode: 'subscription',
      current: false,
      headroom: { window: '5h', remainingFraction: 0.64 },
      resetsAtMs: Date.now() + 65 * 60_000,
      disabled: null,
    },
    {
      account: 'personal',
      plan: 'Claude Pro',
      authMode: 'subscription',
      current: false,
      headroom: { window: '5h', remainingFraction: 0 },
      resetsAtMs: Date.now() + 12 * 60_000,
      disabled: { reason: 'limited', message: '5-hour limit, resets in 12m' },
    },
  ],
};

function source(agents: string[], items: AccountPickerItems = ITEMS) {
  const load = vi.fn((agent: string) => Promise.resolve({ ...items, agent }));
  const accounts: LaunchAccountSource = { agents, load };
  return { accounts, load };
}

function renderModal(accounts: LaunchAccountSource | undefined) {
  const applied: LaunchOptions[] = [];
  render(() => (
    <LaunchOptionsModal
      isOpen={true}
      onClose={() => {}}
      onApply={options => applied.push(options)}
      {...(accounts ? { accounts } : {})}
    />
  ));
  return applied;
}

const options = () => screen.getAllByTestId('account-picker-option');
const optionIds = () => options().map(option => option.getAttribute('data-option-id'));

describe('Account rows of the launch dialog', () => {
  afterEach(() => {
    cleanup();
    vi.restoreAllMocks();
  });

  it('shows one Account row per agent of the draft, on the default Auto entry', () => {
    const { accounts } = source(['claude', 'codex']);
    renderModal(accounts);
    expect(screen.getByTestId('launch-account-row-0').textContent).toBe('Auto · balanced');
    expect(screen.getByTestId('launch-account-row-1').textContent).toBe('Auto · balanced');
    expect(screen.getByTestId('launch-account-row-0').getAttribute('aria-label')).toBe(
      'Account (claude): Auto · balanced',
    );
    expect(screen.queryByTestId('launch-account-row-2')).toBeNull();
  });

  it('shows no Account row when the draft has no agent or no source is given', () => {
    renderModal(undefined);
    expect(screen.queryByTestId('launch-account-section')).toBeNull();
    cleanup();
    renderModal(source([]).accounts);
    expect(screen.queryByTestId('launch-account-section')).toBeNull();
  });

  it('numbers the rows of an agent that the draft has more than once', () => {
    expect(accountRowLabels(['claude', 'codex', 'claude'])).toEqual([
      'Account (claude #1)',
      'Account (codex)',
      'Account (claude #2)',
    ]);
  });

  it('opens the picker for the agent of the row and lists what the endpoint answers', async () => {
    const { accounts, load } = source(['claude', 'codex']);
    renderModal(accounts);
    fireEvent.click(screen.getByTestId('launch-account-row-1'));

    expect(load).toHaveBeenCalledWith('codex');
    expect(screen.getByRole('dialog', { name: 'Choose an account for codex' })).toBeTruthy();
    expect(screen.getByTestId('account-picker-loading')).toBeTruthy();
    await waitFor(() => expect(options()).toHaveLength(4));
    expect(optionIds()).toEqual([
      'auto:balanced',
      'auto:highest-limit',
      'account:work',
      'account:personal',
    ]);
    // The filter box has focus when the dialog opens.
    expect(document.activeElement).toBe(screen.getByTestId('account-picker-filter'));
  });

  it('shows a limited account disabled with its reason, readable by a screen reader', async () => {
    renderModal(source(['claude']).accounts);
    fireEvent.click(screen.getByTestId('launch-account-row-0'));
    await waitFor(() => expect(options()).toHaveLength(4));

    const limited = options()[3]!;
    expect(limited.getAttribute('aria-disabled')).toBe('true');
    const reasonId = limited.getAttribute('aria-describedby')!;
    expect(document.getElementById(reasonId)?.textContent).toBe('5-hour limit, resets in 12m');
    expect(options()[2]!.getAttribute('aria-disabled')).toBeNull();
  });

  it('chooses an account by a click, with no confirm step, and Apply carries it', async () => {
    const { accounts } = source(['claude', 'codex']);
    const applied = renderModal(accounts);
    fireEvent.click(screen.getByTestId('launch-account-row-0'));
    await waitFor(() => expect(options()).toHaveLength(4));
    fireEvent.click(options()[2]!);

    // The dialog closed at once and the row shows the account.
    expect(screen.queryByTestId('account-picker')).toBeNull();
    expect(screen.getByTestId('launch-account-row-0').textContent).toBe('work');
    expect(screen.getByTestId('launch-account-row-1').textContent).toBe('Auto · balanced');

    fireEvent.click(screen.getByTestId('launch-options-apply'));
    expect(applied[0]!.accountChoices).toEqual([
      { agent: 'claude', choice: { kind: 'account', account: 'work' } },
      { agent: 'codex', choice: null },
    ]);
  });

  it('chooses an Auto entry with the keyboard: arrows then Enter', async () => {
    const { accounts } = source(['claude']);
    const applied = renderModal(accounts);
    fireEvent.click(screen.getByTestId('launch-account-row-0'));
    await waitFor(() => expect(options()).toHaveLength(4));

    const filter = screen.getByTestId('account-picker-filter');
    fireEvent.keyDown(filter, { key: 'ArrowDown' });
    expect(options()[1]!.getAttribute('aria-selected')).toBe('true');
    expect(filter.getAttribute('aria-activedescendant')).toBe(options()[1]!.id);
    fireEvent.keyDown(filter, { key: 'Enter' });

    expect(screen.getByTestId('launch-account-row-0').textContent).toBe('Auto · highest-limit');
    fireEvent.click(screen.getByTestId('launch-options-apply'));
    expect(applied[0]!.accountChoices).toEqual([
      {
        agent: 'claude',
        choice: { kind: 'strategy', strategy: 'highest-limit', isDefault: false },
      },
    ]);
  });

  it('cannot choose a limited account: a click and Enter leave the dialog open and the row unchanged', async () => {
    const applied = renderModal(source(['claude']).accounts);
    fireEvent.click(screen.getByTestId('launch-account-row-0'));
    await waitFor(() => expect(options()).toHaveLength(4));

    fireEvent.click(options()[3]!);
    expect(screen.getByTestId('account-picker')).toBeTruthy();
    const filter = screen.getByTestId('account-picker-filter');
    fireEvent.input(filter, { target: { value: 'personal' } });
    expect(optionIds()).toEqual(['account:personal']);
    fireEvent.keyDown(filter, { key: 'Enter' });
    expect(screen.getByTestId('account-picker')).toBeTruthy();
    expect(screen.getByTestId('account-picker-hint').textContent).toBe(
      '5-hour limit, resets in 12m',
    );

    fireEvent.keyDown(filter, { key: 'Escape' });
    expect(screen.queryByTestId('account-picker')).toBeNull();
    expect(screen.getByTestId('launch-account-row-0').textContent).toBe('Auto · balanced');
    fireEvent.click(screen.getByTestId('launch-options-apply'));
    expect(applied[0]!.accountChoices).toEqual([{ agent: 'claude', choice: null }]);
  });

  it('closes on Escape without closing the launch dialog, and returns focus to the row', async () => {
    const onClose = vi.fn();
    render(() => (
      <LaunchOptionsModal
        isOpen={true}
        onClose={onClose}
        onApply={() => {}}
        accounts={source(['claude']).accounts}
      />
    ));
    fireEvent.click(screen.getByTestId('launch-account-row-0'));
    await waitFor(() => expect(options()).toHaveLength(4));
    fireEvent.keyDown(screen.getByTestId('account-picker-filter'), { key: 'Escape' });

    expect(screen.queryByTestId('account-picker')).toBeNull();
    expect(onClose).not.toHaveBeenCalled();
    await waitFor(() =>
      expect(document.activeElement).toBe(screen.getByTestId('launch-account-row-0')),
    );
  });

  it('shows a failed load as an error in place of the list', async () => {
    const load = vi.fn(() => Promise.reject(new Error('503 Service Unavailable')));
    renderModal({ agents: ['claude'], load });
    fireEvent.click(screen.getByTestId('launch-account-row-0'));
    await waitFor(() =>
      expect(screen.getByTestId('account-picker-error').textContent).toBe(
        '503 Service Unavailable',
      ),
    );
    expect(screen.queryAllByTestId('account-picker-option')).toHaveLength(0);
  });

  it('keeps a choice while the agent at its position is unchanged', async () => {
    const [accountsAgents, setAgents] = (await import('solid-js')).createSignal([
      'claude',
      'codex',
    ]);
    const applied: LaunchOptions[] = [];
    const load = vi.fn((agent: string) => Promise.resolve({ ...ITEMS, agent }));
    render(() => (
      <LaunchOptionsModal
        isOpen={true}
        onClose={() => {}}
        onApply={o => applied.push(o)}
        accounts={{ agents: accountsAgents(), load }}
      />
    ));
    fireEvent.click(screen.getByTestId('launch-account-row-0'));
    await waitFor(() => expect(options()).toHaveLength(4));
    fireEvent.click(options()[2]!);

    // The draft's first agent changed: the pin does not land on another agent.
    setAgents(['codex', 'codex']);
    await waitFor(() =>
      expect(screen.getByTestId('launch-account-row-0').textContent).toBe('Auto · balanced'),
    );
    fireEvent.click(screen.getByTestId('launch-options-apply'));
    expect(applied[0]!.accountChoices).toEqual([
      { agent: 'codex', choice: null },
      { agent: 'codex', choice: null },
    ]);
  });
});
