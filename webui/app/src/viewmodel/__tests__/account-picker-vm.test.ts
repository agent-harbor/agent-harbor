/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Account picker ViewModel tests (WPAR-AREQ4 of specs/WebUI-PRD.md; ACCP-AREQ1
 * and ACCP-AREQ2 of specs/Credentials-Management.md; TPK-AREQ2 to TPK-AREQ4 of
 * specs/TUI-PRD.md, which the web picker adopts).
 *
 * The fixture is typed with the REST contract's own `AccountPickerItems` and is
 * the example of specs/REST-Service/API.md § Account Picker Items, so a change
 * of the wire shape fails to compile here. The ViewModel is pure: no DOM, no
 * mocks; keys and clicks are injected as plain events.
 */

import { describe, it, expect, vi } from 'vitest';
import type { AccountPickerItems } from '@agent-harbor/rest-client';
import {
  AccountPickerVM,
  accountChoiceLabel,
  accountChoiceSettings,
  accountPickerRows,
  filterRows,
  formatSpanMs,
  matchField,
  percentLeft,
  type AccountPickerChoice,
} from '../account-picker-vm';

const NOW = 1_762_503_000_000;
const MINUTE = 60_000;

/** The endpoint's example answer, plus a signed-out account with no reading. */
const ITEMS: AccountPickerItems = {
  agent: 'claude',
  pinned: false,
  strategies: [
    {
      name: 'balanced',
      title: 'Balanced (default)',
      description: 'Prefers preferred accounts, then weighs load, health and usage windows',
      default: true,
    },
    {
      name: 'highest-limit',
      title: 'Highest limit',
      description: 'The account with the most headroom first',
      default: false,
    },
    {
      name: 'round-robin',
      title: 'Round robin',
      description: 'The least recently used account first',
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
      resetsAtMs: NOW + 65 * MINUTE,
      disabled: null,
    },
    {
      account: 'personal',
      plan: 'Claude Pro',
      authMode: 'subscription',
      current: false,
      headroom: { window: '5h', remainingFraction: 0 },
      resetsAtMs: NOW + 12 * MINUTE,
      disabled: {
        reason: 'limited',
        message: '5-hour limit, resets in 12m',
        untilMs: NOW + 12 * MINUTE,
      },
    },
    {
      account: 'old',
      plan: null,
      authMode: null,
      current: false,
      headroom: null,
      resetsAtMs: null,
      disabled: { reason: 'unavailable', message: 'signed out' },
    },
  ],
};

function makePicker(overrides: { current?: AccountPickerChoice | null } = {}) {
  const onChoose = vi.fn();
  const onClose = vi.fn();
  const vm = new AccountPickerVM({
    agent: 'claude',
    now: () => NOW,
    onChoose,
    onClose,
    ...overrides,
  });
  vm.setItems(ITEMS);
  return { vm, onChoose, onClose };
}

const ids = (vm: AccountPickerVM) => vm.rows.map(row => row.id);

describe('rows', () => {
  it('lists the endpoint items in the order it answers: Auto entries, then accounts', () => {
    const { vm } = makePicker();
    expect(ids(vm)).toEqual([
      'auto:balanced',
      'auto:highest-limit',
      'auto:round-robin',
      'account:work',
      'account:personal',
      'account:old',
    ]);
    expect(vm.rows[0]?.title).toBe('Auto · Balanced (default)');
  });

  it('says plan, headroom and reset as the endpoint states them, and never guesses', () => {
    const rows = accountPickerRows(ITEMS, NOW);
    expect(rows[3]?.details).toEqual(['Claude Max 20x', '5h 64% left', 'resets in 1h 5m']);
    // A limited account's reason already says when it resets.
    expect(rows[4]?.details).toEqual(['Claude Pro', '5h 0% left']);
    expect(rows[5]?.details).toEqual(['no reading']);
  });

  it('carries the server reason of a disabled account and nothing for the others', () => {
    const rows = accountPickerRows(ITEMS, NOW);
    expect(rows[3]?.disabled).toBeNull();
    expect(rows[4]?.disabled).toEqual({
      reason: 'limited',
      message: '5-hour limit, resets in 12m',
    });
    expect(rows[5]?.disabled).toEqual({ reason: 'unavailable', message: 'signed out' });
  });

  it('shows a policy-denied and a current account disabled with the reason it is given', () => {
    const items: AccountPickerItems = {
      ...ITEMS,
      accounts: [
        {
          ...ITEMS.accounts[0]!,
          disabled: { reason: 'policy', message: 'not permitted by policy' },
        },
        { ...ITEMS.accounts[1]!, disabled: { reason: 'current', message: 'the current account' } },
      ],
    };
    const rows = accountPickerRows(items, NOW);
    expect(rows[3]?.disabled?.reason).toBe('policy');
    expect(rows[4]?.disabled?.message).toBe('the current account');
  });

  it('says spans in the two coarsest units', () => {
    expect(formatSpanMs(-5)).toBe('<1m');
    expect(formatSpanMs(59_999)).toBe('<1m');
    expect(formatSpanMs(12 * MINUTE)).toBe('12m');
    expect(formatSpanMs(60 * MINUTE)).toBe('1h');
    expect(formatSpanMs(65 * MINUTE)).toBe('1h 5m');
    expect(formatSpanMs(24 * 60 * MINUTE)).toBe('1d');
    expect(formatSpanMs((2 * 24 + 3) * 60 * MINUTE)).toBe('2d 3h');
    expect(percentLeft(0.644)).toBe('64% left');
  });
});

describe('fuzzy filter (TPK-AREQ2)', () => {
  it('matches a substring or an in-order subsequence, case-insensitively', () => {
    expect(matchField('feature/new-ui', 'ftr')?.indices).toEqual([0, 3, 5]);
    expect(matchField('Personal', 'ERS')).toEqual({ score: 100, indices: [1, 2, 3] });
    expect(matchField('work', 'wx')).toBeNull();
    expect(matchField('work', '')?.indices).toEqual([]);
  });

  it('scores 100 for a substring, else 10 per matched character plus 5 per consecutive one', () => {
    // w-o-r-k: "wk" matches 2 characters, not consecutive.
    expect(matchField('work', 'wk')?.score).toBe(20);
    // "wor" is a substring.
    expect(matchField('work', 'wor')?.score).toBe(100);
    // "ok" inside "o_k": 2 matched, not consecutive.
    expect(matchField('o_k', 'ok')?.score).toBe(20);
  });

  it('keeps every row in the endpoint order for an empty filter', () => {
    const { vm } = makePicker();
    vm.setFilter('');
    expect(vm.rows).toHaveLength(6);
  });

  it('matches an account by its name and by its plan', () => {
    const { vm } = makePicker();
    vm.setFilter('pers');
    expect(ids(vm)).toEqual(['account:personal']);
    vm.setFilter('max 20');
    expect(ids(vm)).toEqual(['account:work']);
  });

  it('matches an Auto entry by "auto", by its name and by its title', () => {
    const { vm } = makePicker();
    vm.setFilter('round');
    expect(ids(vm)).toEqual(['auto:round-robin']);
    vm.setFilter('balanced');
    expect(ids(vm)).toEqual(['auto:balanced']);
  });

  it('ranks substring matches before subsequence matches, equal scores in order', () => {
    const named = (account: string): AccountPickerItems['accounts'][number] => ({
      ...ITEMS.accounts[0]!,
      account,
      plan: null,
    });
    const rows = accountPickerRows(
      {
        ...ITEMS,
        strategies: [],
        accounts: [named('abc'), named('ac-1'), named('xac'), named('a-c')],
      },
      NOW,
    );
    // "ac" is a substring of ac-1 and xac (score 100, in the endpoint order); abc
    // and a-c only contain it in order (score 20 each, in the endpoint order).
    expect(filterRows(rows, 'ac').map(row => row.id)).toEqual([
      'account:ac-1',
      'account:xac',
      'account:abc',
      'account:a-c',
    ]);
    expect(filterRows(rows, 'wk')).toEqual([]);
  });

  it('highlights the matched characters of the title', () => {
    const { vm } = makePicker();
    vm.setFilter('wrk');
    expect(vm.rows[0]?.id).toBe('account:work');
    expect(vm.rows[0]?.matchedIndices).toEqual([0, 2, 3]);
  });

  it('still lists a disabled account that matches', () => {
    const { vm } = makePicker();
    vm.setFilter('personal');
    expect(vm.rows[0]?.disabled?.reason).toBe('limited');
  });

  it('says so when nothing matches and puts the highlight back on the first row', () => {
    const { vm } = makePicker();
    vm.move(3);
    vm.setFilter('zzz');
    expect(vm.rows).toHaveLength(0);
    expect(vm.hasNoMatch).toBe(true);
    vm.setFilter('');
    expect(vm.highlightedIndex).toBe(0);
  });
});

describe('load states', () => {
  it('shows loading until the endpoint answers, then the items', () => {
    const vm = new AccountPickerVM({ agent: 'claude', now: () => NOW });
    expect(vm.status).toBe('loading');
    expect(vm.rows).toHaveLength(0);
    vm.setItems(ITEMS);
    expect(vm.status).toBe('ready');
    expect(vm.rows).toHaveLength(6);
  });

  it('shows a failed load as an error in place of the list', () => {
    const vm = new AccountPickerVM({ agent: 'claude', now: () => NOW });
    vm.setItems(ITEMS);
    vm.setError('503 Service Unavailable');
    expect(vm.status).toBe('error');
    expect(vm.error).toBe('503 Service Unavailable');
    expect(vm.rows).toHaveLength(0);
    expect(vm.choose()).toBe(false);
  });

  it('says an endpoint answer with no item at all is empty', () => {
    const vm = new AccountPickerVM({ agent: 'claude', now: () => NOW });
    vm.setItems({ agent: 'claude', pinned: false, strategies: [], accounts: [] });
    expect(vm.isEmpty).toBe(true);
  });

  it('opens with the highlight on the row of the present choice', () => {
    const { vm } = makePicker({ current: { kind: 'account', account: 'personal' } });
    expect(vm.highlightedRow?.id).toBe('account:personal');
  });

  it('notifies subscribers of every change until they unsubscribe', () => {
    const { vm } = makePicker();
    const listener = vi.fn();
    const off = vm.subscribe(listener);
    vm.setFilter('w');
    expect(listener).toHaveBeenCalledTimes(1);
    off();
    vm.setFilter('wo');
    expect(listener).toHaveBeenCalledTimes(1);
  });
});

describe('keys (TPK-AREQ3 as adapted for the web)', () => {
  it('moves the highlight with the arrows in either focus and clamps at the ends', () => {
    const { vm } = makePicker();
    expect(vm.handleKey({ key: 'ArrowUp' })).toBe(true);
    expect(vm.highlightedIndex).toBe(0);
    vm.handleKey({ key: 'ArrowDown' });
    vm.handleKey({ key: 'ArrowDown' });
    expect(vm.highlightedIndex).toBe(2);
    vm.setFocus('list');
    vm.handleKey({ key: 'ArrowDown' });
    expect(vm.highlightedIndex).toBe(3);
    for (let i = 0; i < 20; i += 1) vm.handleKey({ key: 'ArrowDown' });
    expect(vm.highlightedIndex).toBe(5);
  });

  it('types j and k into the filter box: they are text there, not navigation', () => {
    const { vm } = makePicker();
    expect(vm.focus).toBe('filter');
    expect(vm.handleKey({ key: 'j' })).toBe(false);
    expect(vm.handleKey({ key: 'k' })).toBe(false);
    expect(vm.highlightedIndex).toBe(0);
  });

  it('moves with j and k once Tab put the focus on the list, and Tab goes back', () => {
    const { vm } = makePicker();
    expect(vm.handleKey({ key: 'Tab' })).toBe(true);
    expect(vm.focus).toBe('list');
    expect(vm.handleKey({ key: 'j' })).toBe(true);
    expect(vm.handleKey({ key: 'j' })).toBe(true);
    expect(vm.highlightedIndex).toBe(2);
    expect(vm.handleKey({ key: 'k' })).toBe(true);
    expect(vm.highlightedIndex).toBe(1);
    vm.handleKey({ key: 'Tab' });
    expect(vm.focus).toBe('filter');
  });

  it('returns the focus to the filter box with / from the list, and types / there', () => {
    const { vm } = makePicker();
    expect(vm.handleKey({ key: '/' })).toBe(false);
    vm.setFocus('list');
    expect(vm.handleKey({ key: '/' })).toBe(true);
    expect(vm.focus).toBe('filter');
  });

  it('pages and jumps: Home and End are the list focus only, the caret keeps them in the filter', () => {
    const { vm } = makePicker();
    expect(vm.handleKey({ key: 'End' })).toBe(false);
    expect(vm.handleKey({ key: 'PageDown' })).toBe(true);
    expect(vm.highlightedIndex).toBe(5);
    expect(vm.handleKey({ key: 'PageUp' })).toBe(true);
    expect(vm.highlightedIndex).toBe(0);
    vm.setFocus('list');
    vm.handleKey({ key: 'End' });
    expect(vm.highlightedIndex).toBe(5);
    vm.handleKey({ key: 'Home' });
    expect(vm.highlightedIndex).toBe(0);
  });

  it('chooses the highlighted account with Enter', () => {
    const { vm, onChoose } = makePicker();
    vm.setFilter('work');
    expect(vm.handleKey({ key: 'Enter' })).toBe(true);
    expect(onChoose).toHaveBeenCalledWith({ kind: 'account', account: 'work' });
  });

  it('chooses an Auto entry with its strategy and the endpoint default flag', () => {
    const { vm, onChoose } = makePicker();
    vm.handleKey({ key: 'Enter' });
    expect(onChoose).toHaveBeenLastCalledWith({
      kind: 'strategy',
      strategy: 'balanced',
      isDefault: true,
    });
    vm.handleKey({ key: 'ArrowDown' });
    vm.handleKey({ key: 'Enter' });
    expect(onChoose).toHaveBeenLastCalledWith({
      kind: 'strategy',
      strategy: 'highest-limit',
      isDefault: false,
    });
  });

  it('chooses nothing on a disabled account: Enter and a click leave the dialog open', () => {
    const { vm, onChoose, onClose } = makePicker();
    vm.setFilter('personal');
    expect(vm.highlightedRow?.disabled?.reason).toBe('limited');
    expect(vm.handleKey({ key: 'Enter' })).toBe(true);
    expect(vm.click(0)).toBe(false);
    vm.setFilter('old');
    expect(vm.choose()).toBe(false);
    expect(onChoose).not.toHaveBeenCalled();
    expect(onClose).not.toHaveBeenCalled();
  });

  it('lets the highlight rest on a disabled row and reads its whole reason in the hint', () => {
    const { vm } = makePicker();
    vm.setFilter('personal');
    expect(vm.hint).toBe('5-hour limit, resets in 12m');
    vm.setFilter('work');
    expect(vm.hint).toBe('Claude Max 20x · 5h 64% left · resets in 1h 5m');
  });

  it('closes without choosing on Escape', () => {
    const { vm, onChoose, onClose } = makePicker();
    expect(vm.handleKey({ key: 'Escape' })).toBe(true);
    expect(onClose).toHaveBeenCalledTimes(1);
    expect(onChoose).not.toHaveBeenCalled();
  });

  it('leaves printable characters and modified keys to the browser', () => {
    const { vm } = makePicker();
    expect(vm.handleKey({ key: 'a' })).toBe(false);
    expect(vm.handleKey({ key: 'Enter', ctrlKey: true })).toBe(false);
    expect(vm.handleKey({ key: 'ArrowDown', metaKey: true })).toBe(false);
  });

  it('chooses the clicked row, as Enter does', () => {
    const { vm, onChoose } = makePicker();
    expect(vm.click(3)).toBe(true);
    expect(onChoose).toHaveBeenCalledWith({ kind: 'account', account: 'work' });
  });
});

describe('what a choice means for the launch (ACCP-AREQ2)', () => {
  const account: AccountPickerChoice = { kind: 'account', account: 'work' };
  const balanced: AccountPickerChoice = { kind: 'strategy', strategy: 'balanced', isDefault: true };
  const roundRobin: AccountPickerChoice = {
    kind: 'strategy',
    strategy: 'round-robin',
    isDefault: false,
  };

  it('pins an account', () => {
    expect(accountChoiceSettings(account)).toEqual({ account: 'work' });
  });

  it('names a strategy other than the default', () => {
    expect(accountChoiceSettings(roundRobin)).toEqual({ accountsStrategy: 'round-robin' });
  });

  it('adds nothing for the default strategy or for no choice', () => {
    expect(accountChoiceSettings(balanced)).toEqual({});
    expect(accountChoiceSettings(null)).toEqual({});
    expect(accountChoiceSettings(undefined)).toEqual({});
  });

  it('labels the row Auto · balanced by default, Auto · <strategy> or the account name', () => {
    expect(accountChoiceLabel(null)).toBe('Auto · balanced');
    expect(accountChoiceLabel(balanced)).toBe('Auto · balanced');
    expect(accountChoiceLabel(roundRobin)).toBe('Auto · round-robin');
    expect(accountChoiceLabel(account)).toBe('work');
  });
});
