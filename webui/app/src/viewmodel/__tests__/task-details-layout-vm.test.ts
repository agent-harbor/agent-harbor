/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { describe, it, expect } from 'vitest';
import { TaskDetailsLayoutVM } from '@agent-harbor/webui-shared/viewmodel/task-details-layout-vm';

describe('TaskDetailsLayoutVM', () => {
  it('defaults both sidebars to visible', () => {
    const vm = new TaskDetailsLayoutVM();
    expect(vm.isTaskListVisible).toBe(true);
    expect(vm.isFilesVisible).toBe(true);
    expect(vm.visibleSidebarCount).toBe(2);
  });

  it('accepts initial visibility config', () => {
    const vm = new TaskDetailsLayoutVM({
      initialTaskListVisible: false,
      initialFilesVisible: true,
    });
    expect(vm.isTaskListVisible).toBe(false);
    expect(vm.isFilesVisible).toBe(true);
    expect(vm.visibleSidebarCount).toBe(1);
  });

  it('toggleTaskList flips visibility', () => {
    const vm = new TaskDetailsLayoutVM();
    expect(vm.isTaskListVisible).toBe(true);
    vm.toggleTaskList();
    expect(vm.isTaskListVisible).toBe(false);
    vm.toggleTaskList();
    expect(vm.isTaskListVisible).toBe(true);
  });

  it('toggleFiles flips visibility', () => {
    const vm = new TaskDetailsLayoutVM();
    expect(vm.isFilesVisible).toBe(true);
    vm.toggleFiles();
    expect(vm.isFilesVisible).toBe(false);
    vm.toggleFiles();
    expect(vm.isFilesVisible).toBe(true);
  });

  it('visibleSidebarCount tracks all 4 combinations', () => {
    const vm = new TaskDetailsLayoutVM();
    expect(vm.visibleSidebarCount).toBe(2);

    vm.toggleTaskList();
    expect(vm.visibleSidebarCount).toBe(1);

    vm.toggleFiles();
    expect(vm.visibleSidebarCount).toBe(0);

    vm.toggleTaskList();
    expect(vm.visibleSidebarCount).toBe(1);
  });
});
