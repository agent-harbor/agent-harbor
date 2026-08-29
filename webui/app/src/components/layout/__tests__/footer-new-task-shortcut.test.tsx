/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Footer keyboard-shortcut tests (Ctrl+N / Cmd+N).
 *
 * The Footer component owns the global "new draft" keyboard handler.
 * The original placeholders for these cases sat in
 * src/state/__tests__/footer-shortcuts.test.ts as `it.skip(...)` notes
 * documenting that they belong at the UI component level rather than
 * inside LiveStore (which only renders the footer text). This file
 * carries that implementation: render Footer in a stub
 * Draft/Focus/TokenUsage context tree, dispatch a `keydown` event with
 * the right modifier + key, and assert that the DraftContext's
 * `createDraft` was invoked.
 *
 * Cmd+N is checked by stubbing `navigator.platform` to a macOS value
 * before the component's `onMount` reads it; the keydown event then
 * fires with `metaKey: true` to mirror what the browser would deliver.
 *
 * The handler also bails out when the keydown target is an editable
 * element (input, textarea, contenteditable). We cover that branch
 * to lock the "don't steal focus while the user is typing" contract.
 */

import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { render, cleanup, fireEvent, screen } from '@solidjs/testing-library';
import { MemoryRouter, Route } from '@solidjs/router';
import { Footer } from '../Footer';
import { DraftContext } from '~/contexts/DraftContext';
import { FocusContext } from '~/contexts/FocusContext';
import { TokenUsageContext } from '~/contexts/TokenUsageContext';
import type { DraftCreate } from '~/lib/api';
import type { JSX } from 'solid-js';
import { createSignal } from 'solid-js';

interface RenderOpts {
  platform?: 'MacIntel' | 'Win32' | 'Linux x86_64';
}

const canonicalRepositoryFreeDraft: DraftCreate = {
  prompt: '',
  repo: { mode: 'none' },
  agents: [],
  runtime: { type: 'local' },
  delivery: { mode: 'patch' },
};

const expectCanonicalRepositoryFreeDraft = (createDraft: ReturnType<typeof vi.fn>) => {
  expect(createDraft).toHaveBeenCalledTimes(1);

  const request = createDraft.mock.calls[0]?.[0] as DraftCreate | undefined;
  expect(request).toStrictEqual(canonicalRepositoryFreeDraft);
  expect(request?.repo).not.toStrictEqual({ mode: 'git', url: '', branch: 'main' });
  expect(request?.runtime).not.toStrictEqual({ type: 'devcontainer' });
  expect(request?.delivery).not.toStrictEqual({ mode: 'pr' });
};

function renderFooter(
  createDraft: (...args: unknown[]) => Promise<unknown>,
  opts: RenderOpts = {},
) {
  const platform = opts.platform ?? 'Linux x86_64';
  Object.defineProperty(window.navigator, 'platform', {
    value: platform,
    configurable: true,
  });

  const draftValue = {
    createDraft,
    updateDraft: vi.fn(),
    deleteDraft: vi.fn(),
    drafts: () => [],
    saveStates: () => new Map(),
    saveStateOf: () => ({ status: 'saved' as const, nextRequestId: 0 }),
    flushPendingSaves: vi.fn(),
    registerDraftCallbacks: vi.fn(),
  };

  const [focusState] = createSignal({
    focusedElement: 'none' as const,
  });
  const focusValue = {
    focusState,
    setDraftFocus: vi.fn(),
    setSessionFocus: vi.fn(),
    setModalFocus: vi.fn(),
    clearFocus: vi.fn(),
  };

  const tokenUsageValue = {
    tokenUsage: () => null,
    setTokenUsage: vi.fn(),
    clearTokenUsage: vi.fn(),
  };

  const Providers = (props: { children: JSX.Element }): JSX.Element => (
    <DraftContext.Provider value={draftValue as unknown as never}>
      <FocusContext.Provider value={focusValue as unknown as never}>
        <TokenUsageContext.Provider value={tokenUsageValue as unknown as never}>
          {props.children}
        </TokenUsageContext.Provider>
      </FocusContext.Provider>
    </DraftContext.Provider>
  );

  return render(() => (
    <MemoryRouter>
      <Route
        path="/"
        component={() => (
          <Providers>
            <Footer />
          </Providers>
        )}
      />
    </MemoryRouter>
  ));
}

describe('Footer keyboard shortcuts', () => {
  beforeEach(() => {
    // Reset any platform override from a previous test.
    Object.defineProperty(window.navigator, 'platform', {
      value: 'Linux x86_64',
      configurable: true,
    });
  });

  afterEach(() => {
    cleanup();
  });

  it('test_footer_new_task_keyboard_shortcut_ctrl_n', async () => {
    const createDraft = vi.fn().mockResolvedValue({ id: 'draft-1' });
    renderFooter(createDraft, { platform: 'Linux x86_64' });

    fireEvent.keyDown(window, { key: 'n', ctrlKey: true });

    expectCanonicalRepositoryFreeDraft(createDraft);
  });

  it('test_footer_new_task_keyboard_shortcut_cmd_n_mac', async () => {
    const createDraft = vi.fn().mockResolvedValue({ id: 'draft-2' });
    renderFooter(createDraft, { platform: 'MacIntel' });

    // Cmd is delivered as metaKey on macOS.
    fireEvent.keyDown(window, { key: 'n', metaKey: true });

    expectCanonicalRepositoryFreeDraft(createDraft);
  });

  it('creates the canonical repository-free draft from the public button', () => {
    const createDraft = vi.fn().mockResolvedValue({ id: 'draft-from-button' });
    renderFooter(createDraft, { platform: 'Linux x86_64' });

    fireEvent.click(screen.getByRole('button', { name: 'New draft task (Ctrl+N)' }));

    expectCanonicalRepositoryFreeDraft(createDraft);
  });

  it('test_footer_new_task_keyboard_shortcut_ignored_when_editable_target_focused', async () => {
    const createDraft = vi.fn();
    const { container } = renderFooter(createDraft, { platform: 'Linux x86_64' });

    // Dispatch a keydown whose target is a textarea, mirroring what
    // happens when the user types Ctrl+N while focused on the draft
    // composer. The handler must bail out instead of stealing focus
    // away from their in-flight edit.
    const textarea = document.createElement('textarea');
    container.appendChild(textarea);
    textarea.focus();

    fireEvent.keyDown(textarea, { key: 'n', ctrlKey: true });

    expect(createDraft).not.toHaveBeenCalled();
  });

  it('keeps verbose shortcut hints off phone-width layouts', () => {
    const createDraft = vi.fn();
    renderFooter(createDraft, { platform: 'Linux x86_64' });

    const newTaskButton = screen.getByRole('button', { name: 'New draft task (Ctrl+N)' });
    const shortcutPrefix = newTaskButton.querySelector('span');
    const shortcutToolbar = screen.getByRole('toolbar', { name: 'Keyboard shortcuts' });

    expect(shortcutPrefix?.className).toContain('hidden');
    expect(shortcutPrefix?.className).toContain('sm:inline');
    expect(shortcutToolbar.className).toContain('hidden');
    expect(shortcutToolbar.className).toContain('sm:flex');
  });
});
