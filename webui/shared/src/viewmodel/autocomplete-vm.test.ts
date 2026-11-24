/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The composer's autocomplete ViewModel (specs/WebUI-PRD.md WAC-AREQ2..7):
 * the token rules, the modes' triggers and contexts, the keys, the ghost
 * text, the states and the history.
 */

import { describe, expect, it, vi } from 'vitest';

import {
  AutocompleteVM,
  findToken,
  ghostTextFor,
  triggersFor,
  type CompletionContext,
  type CompletionItem,
  type CompletionRequest,
  type CompletionResult,
  type ComposerAutocompleteService,
} from './autocomplete-vm';

const file = (path: string, score = 1): CompletionItem => ({
  label: path,
  replacement: `@${path}`,
  kind: path.endsWith('/') ? 'directory' : 'workspace-file',
  score,
});

function setup(
  answer: (request: CompletionRequest) => CompletionResult | Promise<CompletionResult>,
  context: CompletionContext = { mode: 'new-task', repositoryId: 'repo-1' },
  history?: string[],
) {
  const requests: CompletionRequest[] = [];
  const service: ComposerAutocompleteService = {
    complete: async request => {
      requests.push(request);
      return answer(request);
    },
    ...(history ? { history: async () => ({ status: 'ok' as const, prompts: history }) } : {}),
  };
  const vm = new AutocompleteVM({ service, context: () => context, debounceMs: 0 });
  /** Types `text` with the caret at its end and waits for the answer. */
  const type = async (text: string, caret = text.length) => {
    vm.update(text, caret);
    await Promise.resolve();
    await Promise.resolve();
  };
  return { vm, requests, type };
}

const FILES = [file('src/main.rs', 3), file('src/lib.rs', 2), file('src/', 1)];

describe('token rules (WAC-AREQ3)', () => {
  const triggers = triggersFor('new-task');

  it('recognises a trigger only at a token start', () => {
    expect(findToken('see @src', 8, triggers)).toMatchObject({ needle: 'src', start: 4 });
    expect(findToken('"@src', 5, triggers)).toMatchObject({ needle: 'src' });
    expect(findToken('user@example.com', 16, triggers)).toBeNull();
    expect(findToken('src/lib.rs', 10, triggers)).toBeNull();
  });

  it('opens @ from its first character, / on the trigger, and never on //', () => {
    expect(findToken('@', 1, triggers)).toBeNull();
    expect(findToken('@a', 2, triggers)).not.toBeNull();
    expect(findToken('/', 1, triggers)).toMatchObject({ needle: '' });
    expect(findToken('//', 2, triggers)).toBeNull();
  });

  it('lets the needle hold / and ., and ends the token at whitespace after the caret', () => {
    const token = findToken('read @src/ma.rs now', 11, triggers)!;
    expect(token.needle).toBe('src/m');
    expect(token.end).toBe(15);
  });
});

describe('the modes (WAC-AREQ2)', () => {
  it('offers the shell palette to a new task only', () => {
    expect(triggersFor('new-task').map(t => t.kind)).toEqual(['at', 'slash', 'backtick']);
    expect(triggersFor('session').map(t => t.kind)).toEqual(['at', 'slash']);
    expect(findToken('`gi', 3, triggersFor('session'))).toBeNull();
  });

  it('names agent commands for a session and workflows for a new task', () => {
    expect(triggersFor('session').find(t => t.kind === 'slash')!.title).toBe(
      'Agent commands and workflows',
    );
    expect(triggersFor('new-task').find(t => t.kind === 'slash')!.title).toBe('Workflows');
  });

  it('adds workspace terms only when turned on', () => {
    expect(triggersFor('new-task', { terms: true }).map(t => t.kind)).toContain('term');
    expect(findToken('auto', 4, triggersFor('new-task'))).toBeNull();
    expect(findToken('auto', 4, triggersFor('new-task', { terms: true }))).toMatchObject({
      needle: 'auto',
    });
  });

  it('asks with the context of its mode', async () => {
    const { requests, type } = setup(() => ({ status: 'ok', items: FILES }), {
      mode: 'session',
      sessionId: 'sess-1',
    });
    await type('@src');
    expect(requests[0]).toMatchObject({
      context: { mode: 'session', sessionId: 'sess-1' },
      trigger: 'at',
      needle: 'src',
    });
  });
});

describe('the menu', () => {
  it('opens on the answer, with nothing highlighted', async () => {
    const { vm, type } = setup(() => ({ status: 'ok', items: FILES }));
    vm.update('@s', 2);
    expect(vm.state.status).toBe('loading');
    await type('@s');
    expect(vm.state.status).toBe('ready');
    expect(vm.state.items).toHaveLength(3);
    expect(vm.state.selected).toBe(-1);
  });

  it('says nothing matches, or why it cannot ask (WAC-AREQ7)', async () => {
    const empty = setup(() => ({ status: 'ok', items: [] }));
    await empty.type('@zz');
    expect(empty.vm.state.status).toBe('empty');
    const down = setup(() => ({ status: 'unavailable', reason: 'No indexed repository.' }));
    await down.type('@zz');
    expect(down.vm.state).toMatchObject({
      status: 'unavailable',
      reason: 'No indexed repository.',
    });
    const failing = setup(() => Promise.reject(new Error('500 Internal')));
    await failing.type('@zz');
    expect(failing.vm.state).toMatchObject({ status: 'unavailable', reason: '500 Internal' });
  });

  it('stays closed when the one match is what is typed', async () => {
    const { vm, type } = setup(() => ({ status: 'ok', items: [file('README.md')] }));
    await type('@README.md');
    expect(vm.state.status).toBe('closed');
  });

  it('opens a repeated needle at once from the cache', async () => {
    const { vm, type } = setup(() => ({ status: 'ok', items: FILES }));
    await type('@s');
    vm.update('', 0);
    vm.update('@s', 2);
    expect(vm.state.status).toBe('ready');
  });

  it('drops a stale answer', async () => {
    let resolveFirst!: (r: CompletionResult) => void;
    const answers = [
      new Promise<CompletionResult>(r => (resolveFirst = r)),
      Promise.resolve<CompletionResult>({ status: 'ok', items: [file('src/lib.rs')] }),
    ];
    const { vm, type } = setup(() => answers.shift()!);
    vm.update('@s', 2);
    await type('@sr');
    resolveFirst({ status: 'ok', items: FILES });
    await Promise.resolve();
    expect(vm.state.items.map(i => i.label)).toEqual(['src/lib.rs']);
  });
});

describe('the keys (WAC-AREQ4)', () => {
  it('moves the highlight with the arrows, stopping at the ends', async () => {
    const { vm, type } = setup(() => ({ status: 'ok', items: FILES }));
    await type('@s');
    expect(vm.keydown({ key: 'ArrowDown' }).handled).toBe(true);
    expect(vm.state.selected).toBe(0);
    vm.keydown({ key: 'ArrowDown' });
    vm.keydown({ key: 'ArrowDown' });
    vm.keydown({ key: 'ArrowDown' });
    expect(vm.state.selected).toBe(2);
    vm.keydown({ key: 'ArrowUp' });
    expect(vm.state.selected).toBe(1);
  });

  it('inserts the highlighted row on Enter, the whole token replaced and a space after', async () => {
    const { vm, type } = setup(() => ({ status: 'ok', items: FILES }));
    await type('fix @s please', 6);
    vm.keydown({ key: 'ArrowDown' });
    vm.keydown({ key: 'ArrowDown' });
    const result = vm.keydown({ key: 'Enter' });
    expect(result.handled).toBe(true);
    expect(result.edit).toEqual({ text: 'fix @src/lib.rs please', caret: 15 });
  });

  it('inserts the first row on Enter when none is highlighted', async () => {
    const { vm, type } = setup(() => ({ status: 'ok', items: FILES }));
    await type('@s');
    expect(vm.keydown({ key: 'Enter' }).edit?.text).toBe('@src/main.rs ');
  });

  it('keeps the menu open after a directory, to descend', async () => {
    const { vm, type, requests } = setup(() => ({ status: 'ok', items: FILES }));
    await type('@s');
    const edit = vm.accept(2)!;
    expect(edit).toEqual({ text: '@src/', caret: 5 });
    expect(requests.at(-1)).toMatchObject({ needle: 'src/' });
  });

  it('leaves Ctrl+Enter, ⌘+Enter and Shift+Enter to the composer', async () => {
    const { vm, type } = setup(() => ({ status: 'ok', items: FILES }));
    await type('@s');
    expect(vm.keydown({ key: 'Enter', ctrlKey: true }).handled).toBe(false);
    expect(vm.keydown({ key: 'Enter', metaKey: true }).handled).toBe(false);
    expect(vm.keydown({ key: 'Enter', shiftKey: true }).handled).toBe(false);
  });

  it('completes the shared part on Tab, then the shortest', async () => {
    const { vm, type } = setup(() => ({
      status: 'ok',
      items: [file('crates/ah-core/x.rs'), file('crates/ah-cli/y.rs')],
    }));
    await type('@cr');
    expect(vm.state.ghost).toEqual({ shared: 'ates/ah-c', shortest: 'li/y.rs' });
    expect(vm.keydown({ key: 'Tab' }).edit?.text).toBe('@crates/ah-c');
  });

  it('accepts the one candidate on Tab; with nothing to insert Tab moves on', async () => {
    const one = setup(() => ({ status: 'ok', items: [file('src/main.rs')] }));
    await one.type('@ma');
    expect(one.vm.keydown({ key: 'Tab' }).edit?.text).toBe('@src/main.rs ');
    const none = setup(() => ({ status: 'ok', items: [file('a/x.rs'), file('b/y.rs')] }));
    await none.type('@x');
    expect(none.vm.keydown({ key: 'Tab' }).handled).toBe(false);
  });

  it('closes on Escape until the text changes', async () => {
    const { vm, type } = setup(() => ({ status: 'ok', items: FILES }));
    await type('@s');
    expect(vm.keydown({ key: 'Escape' }).handled).toBe(true);
    expect(vm.state.status).toBe('closed');
    vm.update('@s', 2);
    expect(vm.state.status).toBe('closed');
    await type('@sr');
    expect(vm.state.status).toBe('ready');
  });

  it('ignores keys while an IME composes', async () => {
    const { vm, type } = setup(() => ({ status: 'ok', items: FILES }));
    await type('@s');
    expect(vm.keydown({ key: 'Enter', isComposing: true }).handled).toBe(false);
  });
});

describe('ghost text (WAC-AREQ5)', () => {
  it('is the shared continuation, then the rest of the shortest', () => {
    expect(ghostTextFor('@sr', ['@src/main.rs', '@src/lib.rs'])).toEqual({
      shared: 'c/',
      shortest: 'lib.rs',
    });
    expect(ghostTextFor('@x', ['@src/x.rs'])).toBeNull();
  });

  it('mirrors the highlighted row', async () => {
    const { vm, type } = setup(() => ({ status: 'ok', items: FILES }));
    await type('@src/m');
    vm.select(0);
    expect(vm.state.ghost).toEqual({ shared: '', shortest: 'ain.rs' });
  });
});

describe('history (WAC-AREQ4)', () => {
  it('recalls earlier prompts with ↑ and ↓ in an empty composer', async () => {
    const { vm } = setup(() => ({ status: 'ok', items: [] }), undefined, ['second', 'first']);
    await vm.prefetchHistory();
    vm.update('', 0);
    expect(vm.keydown({ key: 'ArrowUp' }).edit?.text).toBe('second');
    expect(vm.keydown({ key: 'ArrowUp' }).edit?.text).toBe('first');
    expect(vm.keydown({ key: 'ArrowUp' }).handled).toBe(false);
    expect(vm.keydown({ key: 'ArrowDown' }).edit?.text).toBe('second');
    expect(vm.keydown({ key: 'ArrowDown' }).edit?.text).toBe('');
  });

  it('leaves the arrows alone once the text is edited, and remembers what was sent', async () => {
    const { vm } = setup(() => ({ status: 'ok', items: [] }), undefined, ['first']);
    await vm.prefetchHistory();
    vm.update('typing', 6);
    expect(vm.keydown({ key: 'ArrowUp' }).handled).toBe(false);
    vm.remember('typing');
    vm.update('', 0);
    expect(vm.keydown({ key: 'ArrowUp' }).edit?.text).toBe('typing');
  });

  it('does nothing without a history service', () => {
    const { vm } = setup(() => ({ status: 'ok', items: [] }));
    vm.update('', 0);
    expect(vm.keydown({ key: 'ArrowUp' }).handled).toBe(false);
  });
});

describe('listeners', () => {
  it('hears every change and stops after dispose', async () => {
    const { vm, type } = setup(() => ({ status: 'ok', items: FILES }));
    const listener = vi.fn();
    vm.subscribe(listener);
    await type('@s');
    expect(listener).toHaveBeenCalled();
    vm.dispose();
    listener.mockClear();
    vm.update('@sr', 3);
    expect(listener).not.toHaveBeenCalled();
  });
});
