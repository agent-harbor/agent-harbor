/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The launch options modal is a modal dialog: it says so to assistive
 * technology and to page-level Escape handlers (the full-screen dashboard's
 * exit, WHOME-AREQ3), and Escape closes it without applying, consuming the
 * key so nothing behind it acts on the same press.
 */

import { cleanup, fireEvent, render, screen } from '@solidjs/testing-library';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { LaunchOptionsModal } from '@agent-harbor/webui-shared/components/task-feed/draft/LaunchOptionsModal';

afterEach(() => cleanup());

describe('LaunchOptionsModal as a dialog', () => {
  it('is a modal dialog named by its title', () => {
    render(() => <LaunchOptionsModal isOpen onClose={() => {}} onApply={() => {}} />);
    const dialog = screen.getByRole('dialog');
    expect(dialog.getAttribute('aria-modal')).toBe('true');
    expect(dialog.getAttribute('aria-labelledby')).toBeTruthy();
    expect(document.getElementById(dialog.getAttribute('aria-labelledby')!)?.textContent).toContain(
      'Advanced Launch Options',
    );
  });

  it('closes on Escape without applying, and consumes the key', () => {
    const onClose = vi.fn();
    const onApply = vi.fn();
    render(() => <LaunchOptionsModal isOpen onClose={onClose} onApply={onApply} />);
    let seen: KeyboardEvent | undefined;
    const behind = (e: KeyboardEvent) => (seen = e);
    document.addEventListener('keydown', behind);
    fireEvent.keyDown(screen.getByRole('dialog'), { key: 'Escape' });
    document.removeEventListener('keydown', behind);
    expect(onClose).toHaveBeenCalledTimes(1);
    expect(onApply).not.toHaveBeenCalled();
    expect(seen?.defaultPrevented).toBe(true);
  });
});
