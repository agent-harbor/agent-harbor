/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { randomUUID } from 'node:crypto';
import { mkdirSync, writeFileSync } from 'node:fs';
import { resolve } from 'node:path';

import { cleanup, fireEvent, render, screen, waitFor } from '@solidjs/testing-library';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { FocusProvider, useFocus } from '../FocusContext';

const mocks = vi.hoisted(() => ({
  getLiveStore: vi.fn(),
  setDraftFocus: vi.fn(),
}));

vi.mock('~/state/live-store', () => ({
  getLiveStore: mocks.getLiveStore,
}));

function writeTestLog(body: string): string {
  const logDir = resolve(process.cwd(), '../../target/test-logs/webui');
  mkdirSync(logDir, { recursive: true });
  const path = resolve(logDir, `focus-context-initialization-${Date.now()}-${randomUUID()}.log`);
  writeFileSync(path, body);
  return path;
}

function FocusProbe() {
  const focus = useFocus();
  return (
    <button onClick={() => focus.setDraftFocus('draft-before-store', 2)}>
      {focus.focusState().focusedElement}:{focus.focusState().focusedDraftId ?? ''}
    </button>
  );
}

describe('FocusContext initialization', () => {
  afterEach(() => {
    cleanup();
    vi.clearAllMocks();
  });

  it('preserves focus changes made before LiveStore resolves', async () => {
    let resolveStore!: (store: unknown) => void;
    mocks.getLiveStore.mockReturnValue(
      new Promise(resolvePromise => {
        resolveStore = resolvePromise;
      }),
    );

    render(() => (
      <FocusProvider>
        <FocusProbe />
      </FocusProvider>
    ));

    await waitFor(() => {
      expect(mocks.getLiveStore).toHaveBeenCalledTimes(1);
    });

    fireEvent.click(screen.getByRole('button'));
    const logPath = writeTestLog(`visible_state=${screen.getByRole('button').textContent}`);
    expect(screen.getByRole('button'), `log: ${logPath}`).toHaveTextContent(
      'draft-textarea:draft-before-store',
    );

    resolveStore({
      setDraftFocus: mocks.setDraftFocus,
      setSessionFocus: vi.fn(),
      setModalFocus: vi.fn(),
      clearFocus: vi.fn(),
      getFocusState: () => ({
        focusedElement: 'draft-textarea',
        focusedDraftId: 'draft-before-store',
        focusedDraftAgentCount: 2,
      }),
    });

    await waitFor(() => {
      expect(mocks.setDraftFocus, `log: ${logPath}`).toHaveBeenCalledWith('draft-before-store', 2);
    });
  });
});
