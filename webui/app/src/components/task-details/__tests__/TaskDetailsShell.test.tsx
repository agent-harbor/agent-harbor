/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { afterEach, describe, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen } from '@solidjs/testing-library';
import { createSignal } from 'solid-js';

import { TaskDetailsShell, TaskDetailsSidebarToggleButton } from '../TaskDetailsShell';
import { TaskDetailsLayoutVM } from '../../../viewmodel/task-details-layout-vm';

describe('TaskDetailsShell', () => {
  afterEach(() => {
    cleanup();
  });

  it('renders the Storybook-aligned three panel layout when both sidebars are visible', () => {
    render(() => (
      <TaskDetailsShell
        layout={new TaskDetailsLayoutVM()}
        taskList={<div>Task history</div>}
        center={<div>Agent activity</div>}
        files={<div>Changed files</div>}
      />
    ));

    expect(screen.getByTestId('task-details-task-list-panel')).toBeTruthy();
    expect(screen.getByTestId('task-details-activity-panel')).toBeTruthy();
    expect(screen.getByTestId('task-details-files-panel')).toBeTruthy();
    expect(screen.getByText('Task history')).toBeTruthy();
    expect(screen.getByText('Agent activity')).toBeTruthy();
    expect(screen.getByText('Changed files')).toBeTruthy();
  });

  it('keeps the center panel visible when both collapsible sidebars are hidden', () => {
    render(() => (
      <TaskDetailsShell
        layout={
          new TaskDetailsLayoutVM({
            initialTaskListVisible: false,
            initialFilesVisible: false,
          })
        }
        taskList={<div>Task history</div>}
        center={<div>Agent activity</div>}
        files={<div>Changed files</div>}
      />
    ));

    expect(screen.queryByTestId('task-details-task-list-panel')).toBeFalsy();
    expect(screen.getByTestId('task-details-activity-panel')).toBeTruthy();
    expect(screen.queryByTestId('task-details-files-panel')).toBeFalsy();
  });

  it('keeps side panels from crushing the activity timeline on narrow screens', () => {
    render(() => (
      <TaskDetailsShell
        layout={new TaskDetailsLayoutVM()}
        taskList={<div>Task history</div>}
        center={<div>Agent activity</div>}
        files={<div>Changed files</div>}
      />
    ));

    expect(screen.getByTestId('task-details-task-list-panel').className).toContain('hidden w-72');
    expect(screen.getByTestId('task-details-task-list-panel').className).toContain('lg:flex');
    expect(screen.getByTestId('task-details-files-panel').className).toContain('w-96 flex-none');
    expect(screen.getByTestId('task-details-files-panel').className).toContain('xl:flex');
    expect(screen.getByTestId('task-details-activity-panel').className).toContain(
      'flex min-w-0 flex-1',
    );
  });

  it('exposes accessible sidebar toggles for the header controls', async () => {
    const onToggle = vi.fn();
    render(() => <TaskDetailsSidebarToggleButton side="right" active={false} onClick={onToggle} />);

    const toggle = screen.getByTestId('task-details-right-sidebar-toggle');
    expect(toggle.getAttribute('aria-label')).toBe('Toggle files panel');
    expect(toggle.getAttribute('aria-pressed')).toBe('false');

    await fireEvent.click(toggle);

    expect(onToggle).toHaveBeenCalledTimes(1);
  });

  describe('resizable', () => {
    function renderResizable(
      initial: 'left' | 'right' | null = null,
      always: { taskList?: boolean; files?: boolean } = {},
    ) {
      const [expanded, setExpanded] = createSignal<'left' | 'right' | null>(initial);
      const onExpandedChange = vi.fn((side: 'left' | 'right' | null) => setExpanded(side));
      render(() => (
        <TaskDetailsShell
          resizable
          taskListAlwaysVisible={always.taskList === true}
          filesAlwaysVisible={always.files === true}
          layout={new TaskDetailsLayoutVM()}
          expanded={expanded()}
          onExpandedChange={onExpandedChange}
          taskList={<input data-testid="tree-search" />}
          center={<div>Agent activity</div>}
          files={<div>Changed files</div>}
        />
      ));
      // jsdom lays nothing out: give the shell a desktop width.
      Object.defineProperty(screen.getByTestId('task-details-shell'), 'clientWidth', {
        configurable: true,
        value: 1440,
      });
      return { expanded, onExpandedChange };
    }

    it('makes each separator focusable and resizes it by 24px with the arrow keys', () => {
      renderResizable();
      const left = screen.getByTestId('task-details-left-resize-handle');
      const panel = screen.getByTestId('task-details-task-list-panel');
      expect(left.getAttribute('tabindex')).toBe('0');
      expect(left.getAttribute('aria-valuenow')).toBe('288');
      expect(left.getAttribute('aria-valuemin')).toBe('220');
      expect(panel.style.width).toBe('288px');

      fireEvent.keyDown(left, { key: 'ArrowRight' });
      expect(panel.style.width).toBe('312px');
      expect(left.getAttribute('aria-valuenow')).toBe('312');
      fireEvent.keyDown(left, { key: 'ArrowLeft' });
      fireEvent.keyDown(left, { key: 'ArrowLeft' });
      expect(panel.style.width).toBe('264px');

      // The right sidebar grows as its separator moves left.
      const right = screen.getByTestId('task-details-right-resize-handle');
      const files = screen.getByTestId('task-details-files-panel');
      fireEvent.keyDown(right, { key: 'ArrowLeft' });
      expect(files.style.width).toBe('408px');
    });

    it('toggles the full width with Enter on a separator', () => {
      const { onExpandedChange } = renderResizable();
      fireEvent.keyDown(screen.getByTestId('task-details-right-resize-handle'), { key: 'Enter' });
      expect(onExpandedChange).toHaveBeenLastCalledWith('right');
    });

    it('collapses the full width on Escape, but not on an Escape typed in a field', () => {
      const { expanded, onExpandedChange } = renderResizable('left');
      fireEvent.keyDown(screen.getByTestId('tree-search'), { key: 'Escape' });
      expect(onExpandedChange).not.toHaveBeenCalled();
      expect(expanded()).toBe('left');
      fireEvent.keyDown(document.body, { key: 'Escape' });
      expect(onExpandedChange).toHaveBeenLastCalledWith(null);
    });

    it('gives a narrow window to the centre as the fixed shell does: the list from lg, the files from xl', () => {
      const { onExpandedChange } = renderResizable();
      const list = screen.getByTestId('task-details-task-list-panel');
      const files = screen.getByTestId('task-details-files-panel');
      expect(list.className).toContain('hidden lg:flex');
      expect(files.className).toContain('hidden xl:flex');
      expect(screen.getByTestId('task-details-left-resize-handle').className).toContain(
        'hidden lg:block',
      );
      expect(screen.getByTestId('task-details-right-resize-handle').className).toContain(
        'hidden xl:block',
      );
      // Widened to the full width (the Files full-width icon), the files show at any width.
      fireEvent.keyDown(screen.getByTestId('task-details-right-resize-handle'), { key: 'Enter' });
      expect(onExpandedChange).toHaveBeenLastCalledWith('right');
      expect(files.classList.contains('hidden')).toBe(false);
      expect(files.style.width).toBe('100%');
    });

    it('keeps a sidebar the page shows at every width (the home tree and changes)', () => {
      renderResizable(null, { taskList: true, files: true });
      for (const id of [
        'task-details-task-list-panel',
        'task-details-files-panel',
        'task-details-left-resize-handle',
        'task-details-right-resize-handle',
      ]) {
        expect(screen.getByTestId(id).classList.contains('hidden')).toBe(false);
      }
    });

    it('ends a drag when the pointer is cancelled', () => {
      renderResizable();
      const left = screen.getByTestId('task-details-left-resize-handle');
      const panel = screen.getByTestId('task-details-task-list-panel');
      fireEvent.pointerDown(left, { button: 0, clientX: 300, pointerId: 1 });
      fireEvent.pointerMove(window, { clientX: 340, pointerId: 1 });
      expect(panel.style.width).toBe('328px');
      fireEvent.pointerCancel(window, { pointerId: 1 });
      fireEvent.pointerMove(window, { clientX: 400, pointerId: 1 });
      expect(panel.style.width).toBe('328px');
    });
  });
});
