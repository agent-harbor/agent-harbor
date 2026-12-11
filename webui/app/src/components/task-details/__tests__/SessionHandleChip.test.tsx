/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * WSID-AREQ1 (specs/WebUI-PRD.md): the task header's handle chip shows the
 * server's `handle.display` as sent, with a copy button that copies the same
 * text. The clipboard is the only fake: the browser API is not present in jsdom.
 */

import { cleanup, fireEvent, render, screen, waitFor } from '@solidjs/testing-library';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { SessionHandleChip } from '@agent-harbor/webui-shared/components/task-details/SessionHandleChip';

let written: string[] = [];

beforeEach(() => {
  written = [];
  Object.defineProperty(navigator, 'clipboard', {
    configurable: true,
    value: { writeText: vi.fn(async (text: string) => void written.push(text)) },
  });
});
afterEach(cleanup);

describe('SessionHandleChip', () => {
  it('wsid_areq1_chip_shows_the_handle_and_copies_exactly_it', async () => {
    render(() => (
      <SessionHandleChip
        handle={{
          text: 'nixos-ci-bare-001:webui-pageperf',
          name: 'webui-pageperf',
          qualifier: 'nixos-ci-bare-001',
          superseded: false,
        }}
      />
    ));

    expect(screen.getByTestId('task-details-handle').textContent).toBe(
      'nixos-ci-bare-001:webui-pageperf',
    );
    const copy = screen.getByRole('button', {
      name: /copy handle nixos-ci-bare-001:webui-pageperf/i,
    });
    fireEvent.click(copy);
    await waitFor(() => expect(written).toEqual(['nixos-ci-bare-001:webui-pageperf']));
  });

  it('wsid_areq1_a_superseded_handle_says_so', () => {
    render(() => (
      <SessionHandleChip handle={{ text: 'm1:a', name: 'a', qualifier: 'm1', superseded: true }} />
    ));
    const chip = screen.getByTestId('task-details-handle');
    expect(chip.getAttribute('data-superseded')).toBe('true');
    expect(chip.getAttribute('title')).toContain('no longer holds');
  });

  it('wsid_areq1_the_copy_button_is_a_button_not_a_submit', () => {
    render(() => (
      <SessionHandleChip handle={{ text: 'm1:a', name: 'a', qualifier: 'm1', superseded: false }} />
    ));
    expect(screen.getByRole('button').getAttribute('type')).toBe('button');
  });
});
