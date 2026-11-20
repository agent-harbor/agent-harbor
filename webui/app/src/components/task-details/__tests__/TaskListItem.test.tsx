/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * WSID-AREQ1 (specs/WebUI-PRD.md): the sidebar's session row shows the handle
 * the server sent as a second, muted monospace line under the title; a long
 * handle truncates at its end with the whole handle in `title`; a row without
 * a handle has no such line and never shows the session id there.
 */

import { cleanup, render, screen } from '@solidjs/testing-library';
import { afterEach, describe, expect, it } from 'vitest';

import { TaskListItem } from '@agent-harbor/webui-shared/components/task-details/TaskListItem';

afterEach(cleanup);

describe('TaskListItem handle line', () => {
  it('wsid_areq1_the_row_shows_the_handle_under_the_title_with_the_whole_handle_in_title', () => {
    render(() => (
      <TaskListItem
        sessionId="s1"
        prompt="Fix the flaky upload test"
        status="running"
        handle={{ text: 'nixos-ci-bare-001:webui-pageperf.2', superseded: false }}
      />
    ));
    const line = screen.getByTestId('task-list-item-handle-s1');
    expect(line.textContent).toBe('nixos-ci-bare-001:webui-pageperf.2');
    expect(line.getAttribute('title')).toBe('nixos-ci-bare-001:webui-pageperf.2');
    expect(line.className).toContain('truncate');
    expect(line.className).toContain('font-mono');
    // The title stays the description.
    expect(screen.getByTestId('task-list-item-s1').textContent).toContain('Fix the flaky upload');
  });

  it('wsid_areq1_a_row_without_a_handle_has_no_handle_line', () => {
    render(() => <TaskListItem sessionId="s2" prompt="Plain" status="running" />);
    expect(screen.queryByTestId('task-list-item-handle-s2')).toBeNull();
  });
});

/**
 * M12a (WebUI-PRD.md § Where the figures come from; WUI-AREQ1 exception): the session
 * row shows the compact cost chip alone, the figure the Show real cost choice selects,
 * with no rate and no popup; a row without a chip shows no figure.
 */
describe('TaskListItem compact cost chip', () => {
  const chip = { text: '$0.61', ariaLabel: 'Session cost $0.61' };

  it('m12a_the_row_shows_the_compact_chip_text_and_its_accessible_name', () => {
    render(() => (
      <TaskListItem sessionId="s3" prompt="Costly" status="completed" costChip={chip} />
    ));
    const figure = screen.getByTestId('task-list-item-cost-s3');
    expect(figure.textContent).toBe('$0.61');
    expect(figure.getAttribute('aria-label')).toBe('Session cost $0.61');
    // The row is still one button: the chip is a figure, not a second control.
    expect(figure.closest('button')).not.toBeNull();
  });

  it('m12a_a_row_without_a_chip_shows_no_figure', () => {
    render(() => <TaskListItem sessionId="s4" prompt="Free" status="completed" costChip={null} />);
    expect(screen.queryByTestId('task-list-item-cost-s4')).toBeNull();
  });
});
