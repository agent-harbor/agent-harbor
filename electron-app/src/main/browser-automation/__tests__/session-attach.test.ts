/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Unit tests of the attach/observe logic behind the automation host's
 * `attachSession`, `observeSessionEvents` and `detachSession`
 * (`specs/Cloud-Session-Event-Capture.md` § Electron/CDP Attach & Live
 * Observation Protocol; CACP-M1). Pure: no Electron, no page.
 */

import { test, expect } from '@playwright/test';

import {
  AttachRequestError,
  AttachedSessionTable,
  LiveTurnDiffer,
  conversationIdOf,
  historyItems,
  turnItemId,
  validateAttachSessionRequest,
  validateDetachSessionRequest,
  type ObservedTurn,
} from '../session-attach';

const providers = new Set(['chatgpt', 'claude', 'gemini', 'grok']);
const isProvider = (service: string) => providers.has(service);

test('conversation ids come from https URLs or bare ids', () => {
  expect(conversationIdOf('https://chatgpt.com/c/68f0c0de-0001')).toBe('68f0c0de-0001');
  expect(conversationIdOf('https://claude.ai/chat/abc_1/')).toBe('abc_1');
  expect(conversationIdOf('  68f0c0de-0001 ')).toBe('68f0c0de-0001');
  for (const bad of ['', 'http://chatgpt.com/c/x', 'https://chatgpt.com/', '../etc', 'a b']) {
    expect(() => conversationIdOf(bad), bad).toThrow(AttachRequestError);
  }
});

test('attach and detach requests are validated', () => {
  const ok = validateAttachSessionRequest(
    {
      service: 'chatgpt',
      targetUrlOrId: 'https://chatgpt.com/c/abc',
      profilePath: '/p',
      cursor: 'turn:0:user:x',
    },
    isProvider,
  );
  expect(ok.service).toBe('chatgpt');
  expect(ok.cursor).toBe('turn:0:user:x');
  expect(() =>
    validateAttachSessionRequest(
      { service: 'nope', targetUrlOrId: 'a', profilePath: '/p' },
      isProvider,
    ),
  ).toThrow(/unknown service/);
  expect(() =>
    validateAttachSessionRequest(
      { service: 'chatgpt', targetUrlOrId: 'a', profilePath: '' },
      isProvider,
    ),
  ).toThrow(/profilePath/);
  expect(validateDetachSessionRequest({ automationSessionId: 'attach-1' })).toEqual({
    automationSessionId: 'attach-1',
    closePage: true,
  });
  expect(
    validateDetachSessionRequest({ automationSessionId: 'attach-1', closePage: false }).closePage,
  ).toBe(false);
  expect(() => validateDetachSessionRequest({})).toThrow(AttachRequestError);
});

test('history items carry stable ids and resume after a cursor', () => {
  const turns: ObservedTurn[] = [
    { role: 'user', content: 'Q1' },
    { role: 'assistant', content: 'A1' },
    { role: 'user', content: 'Q2' },
  ];
  const items = historyItems(turns);
  expect(items.map(i => i.content)).toEqual(['Q1', 'A1', 'Q2']);
  expect(items[1].id).toBe(turnItemId(1, turns[1]));
  expect(historyItems(turns)[1].id).toBe(items[1].id);
  expect(historyItems(turns, items[1].id).map(i => i.content)).toEqual(['Q2']);
  // An unknown cursor answers everything rather than nothing.
  expect(historyItems(turns, 'gone')).toHaveLength(3);
});

test('the live differ reports new user turns, assistant growth and completion once', () => {
  const differ = new LiveTurnDiffer([
    { role: 'user', content: 'Q1' },
    { role: 'assistant', content: 'A1' },
  ]);
  // Nothing changed: nothing reported (no duplicate of the history).
  expect(
    differ.next([
      { role: 'user', content: 'Q1' },
      { role: 'assistant', content: 'A1' },
    ]),
  ).toEqual([]);
  const second = differ.next([
    { role: 'user', content: 'Q1' },
    { role: 'assistant', content: 'A1' },
    { role: 'user', content: 'Q2' },
    { role: 'assistant', content: 'Use a' },
  ]);
  // The history's last answer completes when the next question appears.
  expect(second.map(e => [e.event, e.content ?? null])).toEqual([
    ['completed', null],
    ['user_message', 'Q2'],
    ['text_delta', 'Use a'],
  ]);
  const third = differ.next([
    { role: 'user', content: 'Q1' },
    { role: 'assistant', content: 'A1' },
    { role: 'user', content: 'Q2' },
    { role: 'assistant', content: 'Use a channel.' },
    { role: 'user', content: 'Q3' },
  ]);
  expect(third.map(e => [e.event, e.content ?? null])).toEqual([
    ['text_delta', ' channel.'],
    ['completed', null],
    ['user_message', 'Q3'],
  ]);
  const ids = [...second, ...third].map(e => e.id);
  expect(new Set(ids).size).toBe(ids.length);
  // A shrunken render re-bases without inventing events.
  expect(differ.next([{ role: 'user', content: 'Q1' }])).toEqual([]);
});

test('one attached session per profile and conversation', () => {
  const table = new AttachedSessionTable<{ page: number }>();
  table.add({
    automationSessionId: 'a1',
    profilePath: '/p',
    resolvedUrl: 'https://x/c/1',
    handle: { page: 1 },
  });
  expect(table.find('/p', 'https://x/c/1')?.automationSessionId).toBe('a1');
  expect(() =>
    table.add({
      automationSessionId: 'a2',
      profilePath: '/p',
      resolvedUrl: 'https://x/c/1',
      handle: { page: 2 },
    }),
  ).toThrow(AttachRequestError);
  table.add({
    automationSessionId: 'a3',
    profilePath: '/q',
    resolvedUrl: 'https://x/c/1',
    handle: { page: 3 },
  });
  expect(table.size).toBe(2);
  expect(table.remove('a1')?.handle.page).toBe(1);
  expect(table.find('/p', 'https://x/c/1')).toBeUndefined();
});
