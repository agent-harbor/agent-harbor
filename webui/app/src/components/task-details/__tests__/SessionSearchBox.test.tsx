/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The top bar's search box (specs/Hub-Synced-Session-Search.md, HSS-AREQ5 to
 * HSS-AREQ9): the `?` key menu from the HSS2 catalogue, value completion, the
 * canonical query it sends, its hits, and its global shortcuts.
 *
 * The session search is the stand-in (`stand-ins/session-search.ts`), which
 * records the parameters the box sends: the hub's filtering is HSS2/HSS3
 * backend work that waits for SDS30, and what is tested here is what the box
 * does with the query (completion, rewriting, the request, the hits, the
 * keys). The Playwright spec `session-search-box.spec.ts` drives the same box
 * on the real pages with the REST route stubbed.
 */

import { cleanup, fireEvent, render, screen, waitFor, within } from '@solidjs/testing-library';
import { afterEach, describe, expect, it, vi } from 'vitest';

import type { SessionSearchParams } from '@agent-harbor/rest-client';
import { SessionSearchBox } from '@agent-harbor/webui-shared/components/task-details/SessionSearchBox';
import {
  createSessionsSearchSource,
  type SearchHit,
  type SearchSource,
} from '@agent-harbor/webui-shared/lib/session-search-results';
import { SESSION_SEARCH_KEYS } from '@agent-harbor/webui-shared/lib/session-search-query';
import { createStandInSessionSearch } from '../../../stand-ins/session-search';

afterEach(cleanup);

function setup(options: Parameters<typeof createStandInSessionSearch>[0] = {}) {
  const sent: SessionSearchParams[] = [];
  const services = createStandInSessionSearch({ delayMs: 0, sent, ...options });
  const navigate = vi.fn();
  const sources: SearchSource[] = [createSessionsSearchSource(services.searchSessions)];
  render(() => (
    <div>
      <input data-testid="other-field" />
      <textarea data-testid="other-area" />
      {/* The terminal's shape: xterm.js keeps its focus in a helper element under `.xterm`. */}
      <div class="xterm" data-testid="terminal">
        <div tabindex="0" data-testid="terminal-screen" />
      </div>
      <SessionSearchBox
        sources={sources}
        values={services.values}
        navigate={navigate}
        debounceMs={0}
        bindShortcuts
      />
    </div>
  ));
  const input = screen.getByTestId('session-search-input') as HTMLInputElement;
  /** Types `text` as the whole value, the caret at its end. */
  const type = (text: string) => {
    input.focus();
    fireEvent.input(input, { target: { value: text } });
  };
  const options_ = () => screen.queryAllByTestId('history-completion-option');
  return { input, type, sent, navigate, options: options_ };
}

describe('SessionSearchBox', () => {
  it('says how to get help in its placeholder', () => {
    const { input } = setup();
    expect(input.placeholder).toBe('Search sessions… Type ? for help');
    expect(input.placeholder.endsWith('Type ? for help')).toBe(true);
  });

  it('opens the key menu on ?, scope keys first, and inserts key: without the ?', async () => {
    const { input, type, options, sent } = setup();
    type('?');
    await waitFor(() => expect(options().length).toBeGreaterThan(0));
    expect(options().map(o => o.dataset['value'])).toEqual(
      SESSION_SEARCH_KEYS.slice(0, 8).map(k => `${k}:`),
    );
    expect(
      options()
        .slice(0, 5)
        .map(o => o.dataset['value']),
    ).toEqual(['title:', 'session:', 'content:', 'issue:', 'milestone:']);
    // A lone `?` is not a search.
    expect(sent).toEqual([]);
    fireEvent.mouseDown(options()[0]!);
    expect(input.value).toBe('title:');
  });

  it('completes values after agent:, and sends the chosen filter in canonical form', async () => {
    const { input, type, options, sent } = setup();
    type('?ag');
    await waitFor(() => expect(options().map(o => o.dataset['value'])).toEqual(['agent:']));
    fireEvent.keyDown(input, { key: 'Enter' });
    expect(input.value).toBe('agent:');
    // The values the box was given (the hub's agents) follow the key.
    await waitFor(() =>
      expect(options().map(o => o.dataset['value'])).toEqual(['claude-code', 'codex']),
    );
    fireEvent.mouseDown(options().find(o => o.dataset['value'] === 'codex')!);
    expect(input.value).toBe('agent:codex');
    await waitFor(() => expect(sent.at(-1)).toEqual({ q: 'agent:codex', limit: 20 }));
    const results = await screen.findByTestId('session-search-results');
    await waitFor(() =>
      expect(
        within(results)
          .getAllByTestId('search-hit')
          .map(hit => hit.dataset['key']),
      ).toEqual(['session:sess-flaky-login']),
    );
  });

  it('sends ?host:x exactly as host:x', async () => {
    const aliased = setup();
    aliased.type('?host:home-pc');
    await waitFor(() => expect(aliased.sent.length).toBe(1));
    // The same query written without the `?` is the same search: not sent again.
    aliased.type('host:home-pc');
    await new Promise(resolve => setTimeout(resolve, 20));
    expect(aliased.sent).toEqual([{ q: 'host:home-pc', limit: 20 }]);
    cleanup();

    const plain = setup();
    plain.type('host:home-pc');
    await waitFor(() => expect(plain.sent.length).toBe(1));
    expect(plain.sent).toEqual(aliased.sent);
  });

  it('writes ?key: out as key: when it loses focus, and leaves a bad term out of the query', async () => {
    const { input, type, sent } = setup();
    type('?host:home-pc flaky foo:bar');
    await waitFor(() => expect(sent.at(-1)?.q).toBe('host:home-pc flaky'));
    fireEvent.blur(input);
    expect(input.value).toBe('host:home-pc flaky foo:bar');
  });

  // Today's hub reads q as plain words: an exclusion sent there would search
  // for the word it excludes, so the box leaves it out of q.
  it('never sends an exclusion to the hub as a word', async () => {
    const { type, sent } = setup();
    type('-draft');
    await new Promise(resolve => setTimeout(resolve, 20));
    expect(sent).toEqual([]);
    type('flaky -draft');
    await waitFor(() => expect(sent.length).toBe(1));
    expect(sent).toEqual([{ q: 'flaky', limit: 20 }]);
  });

  it('lists hits with excerpt, source, host and agent badges and the session and recording links', async () => {
    const { input, type, navigate } = setup();
    type('flaky');
    const results = await screen.findByTestId('session-search-results');
    const hits = await within(results).findAllByTestId('search-hit');
    expect(hits.map(h => h.dataset['key'])).toEqual([
      'session:sess-flaky-login',
      'session:sess-imported-notes',
    ]);
    const first = hits[0]!;
    expect(within(first).getByTestId('search-hit-excerpt').textContent).toContain('flaky on CI');
    const badges = [...first.querySelectorAll('[data-badge]')].map(b => [
      (b as HTMLElement).dataset['badge'],
      b.textContent,
    ]);
    expect(badges).toEqual([
      ['source', 'native'],
      ['host', 'exec-gpu'],
      ['agent', 'codex'],
    ]);
    expect(within(first).getByTestId('search-hit-title').getAttribute('href')).toBe(
      '/tasks/sess-flaky-login',
    );
    expect(first.querySelector('[data-link="recording"]')?.getAttribute('href')).toBe(
      '/api/v1/sessions/sess-flaky-login/recording',
    );
    expect(hits[1]!.querySelector('[data-badge="source"]')?.textContent).toBe('imported');
    expect(hits[1]!.querySelector('[data-badge="host"]')?.textContent).toBe('home-pc');
    expect(first.dataset['kind']).toBe('session');
    // The arrows move, Enter opens the active hit's page.
    fireEvent.keyDown(input, { key: 'ArrowDown' });
    expect(hits[1]!.hasAttribute('data-highlighted')).toBe(true);
    fireEvent.keyDown(input, { key: 'Enter' });
    expect(navigate).toHaveBeenCalledWith('/tasks/sess-imported-notes');
  });

  it('says when nothing matches, while it searches, and when the search fails', async () => {
    const empty = setup();
    empty.type('zqxjvw');
    expect(await screen.findByTestId('session-search-no-hits')).toBeTruthy();
    cleanup();

    const pending = setup({ pending: true });
    pending.type('flaky');
    const results = await screen.findByTestId('session-search-results');
    expect(results.dataset['state']).toBe('loading');
    expect(results.textContent).toContain('Searching…');
    cleanup();

    const failing = setup({ failing: 'the index is rebuilding' });
    failing.type('flaky');
    const error = await screen.findByTestId('session-search-error');
    expect(error.textContent).toBe('Sessions: the search failed: the index is rebuilding');
    expect(screen.queryByTestId('session-search-no-hits')).toBeNull();
  });

  it('cancels an older search when a newer query starts, and drops its late answer', async () => {
    const signals: AbortSignal[] = [];
    const answers: ((hits: SearchHit[]) => void)[] = [];
    const source: SearchSource = {
      id: 'sessions',
      items: 'sessions',
      label: 'Sessions',
      search: (_request, signal) =>
        new Promise(resolve => {
          signals.push(signal);
          answers.push(resolve);
        }),
    };
    render(() => <SessionSearchBox sources={[source]} navigate={vi.fn()} debounceMs={0} />);
    const input = screen.getByTestId('session-search-input') as HTMLInputElement;
    input.focus();
    fireEvent.input(input, { target: { value: 'flaky' } });
    await waitFor(() => expect(signals).toHaveLength(1));
    fireEvent.input(input, { target: { value: 'flaky login' } });
    await waitFor(() => expect(signals).toHaveLength(2));
    expect(signals[0]!.aborted).toBe(true);
    expect(signals[1]!.aborted).toBe(false);
    // The aborted search answers late: its hits are not drawn.
    const hit = (key: string): SearchHit => ({
      key,
      kind: 'session',
      title: key,
      badges: [],
      links: [],
    });
    answers[0]!([hit('session:old')]);
    answers[1]!([hit('session:new')]);
    await waitFor(() =>
      expect(screen.getAllByTestId('search-hit').map(h => h.dataset['key'])).toEqual([
        'session:new',
      ]),
    );
    // The same query again (a space added) is not sent again.
    fireEvent.input(input, { target: { value: 'flaky  login ' } });
    await new Promise(resolve => setTimeout(resolve, 20));
    expect(signals).toHaveLength(2);
  });

  describe('global shortcuts (HSS-AREQ9)', () => {
    it('Ctrl+K focuses the box with no scope, selecting what it holds', () => {
      const { input, type } = setup();
      type('flaky');
      input.blur();
      document.body.focus();
      fireEvent.keyDown(document.body, { key: 'k', ctrlKey: true });
      expect(document.activeElement).toBe(input);
      expect(input.value).toBe('flaky');
      expect([input.selectionStart, input.selectionEnd]).toEqual([0, 5]);
    });

    it('Ctrl+Shift+K focuses the box with title: entered, the caret after it', () => {
      const { input, sent } = setup();
      fireEvent.keyDown(document.body, { key: 'K', ctrlKey: true, shiftKey: true });
      expect(document.activeElement).toBe(input);
      expect(input.value).toBe('title:');
      expect(input.selectionStart).toBe(6);
      expect(sent).toEqual([]);
    });

    it('neither fires while typing in another field', () => {
      const { input } = setup();
      for (const id of ['other-field', 'other-area']) {
        const field = screen.getByTestId(id);
        field.focus();
        const plain = fireEvent.keyDown(field, { key: 'k', ctrlKey: true });
        const titled = fireEvent.keyDown(field, { key: 'K', ctrlKey: true, shiftKey: true });
        // Not taken: the default (the field's own) is left alone.
        expect(plain).toBe(true);
        expect(titled).toBe(true);
        expect(document.activeElement).toBe(field);
        expect(input.value).toBe('');
      }
    });

    it('neither fires in the terminal', () => {
      const { input } = setup();
      const terminal = screen.getByTestId('terminal-screen');
      terminal.focus();
      expect(fireEvent.keyDown(terminal, { key: 'k', ctrlKey: true })).toBe(true);
      expect(fireEvent.keyDown(terminal, { key: 'K', ctrlKey: true, shiftKey: true })).toBe(true);
      expect(document.activeElement).toBe(terminal);
      expect(input.value).toBe('');
    });

    it('Ctrl+Shift+K in the box itself enters title:', () => {
      const { input, type } = setup();
      type('flaky');
      fireEvent.keyDown(input, { key: 'K', ctrlKey: true, shiftKey: true });
      expect(input.value).toBe('title:');
    });
  });
});
