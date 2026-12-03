/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { cleanup, render } from '@solidjs/testing-library';
import { afterEach, describe, expect, it, vi } from 'vitest';

const searchParams = vi.hoisted(() => ({ value: {} as Record<string, unknown> }));
const createPagesVM = vi.hoisted(() => vi.fn(() => ({ pageFor: vi.fn() })));

vi.mock('@solidjs/router', () => ({
  useSearchParams: () => [searchParams.value, () => undefined],
}));

vi.mock('../../../contexts/InboxContext', () => ({
  useInbox: () => undefined,
}));

vi.mock('../../../pages/task-details/services-context', () => ({
  useTaskDetailsServices: () => ({}),
}));

vi.mock('../../../pages/task-details/task-details-pages-vm', () => ({
  createTaskDetailsPagesVM: createPagesVM,
}));

vi.mock('../../../pages/task-details/TaskDetailsWarmPageView', () => ({
  TaskDetailsWarmPageView: () => null,
}));

import TaskDetailsPage from '../tasks/[id]';

describe('the task page route reads ?panel=', () => {
  afterEach(() => {
    cleanup();
    createPagesVM.mockClear();
  });

  it('opens the popup the panel names, on the page it shows', () => {
    searchParams.value = { panel: 'context' };
    render(() => <TaskDetailsPage />);
    expect(createPagesVM).toHaveBeenCalledWith(expect.anything(), expect.anything(), 'context');
  });

  it('opens no popup for a version panel', () => {
    searchParams.value = { panel: 'version' };
    render(() => <TaskDetailsPage />);
    expect(createPagesVM).toHaveBeenCalledWith(expect.anything(), expect.anything(), undefined);
  });
});
