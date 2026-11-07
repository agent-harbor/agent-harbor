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
