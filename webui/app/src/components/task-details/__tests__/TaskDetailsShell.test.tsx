/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { appendFileSync, statSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen } from '@solidjs/testing-library';
import { createSignal } from 'solid-js';

import {
  TaskDetailsShell,
  SIDEBAR_TOGGLE_DOUBLE_CLICK_MS,
  TaskDetailsSidebarToggleButton,
  fitSidebarWidths,
} from '@agent-harbor/webui-shared/components/task-details/TaskDetailsShell';
import { TaskDetailsLayoutVM } from '@agent-harbor/webui-shared/viewmodel/task-details-layout-vm';
import { createShownSidebars } from '@agent-harbor/webui-shared/lib/sidebar-preference';

// ---- per-test log file (the widths tests write what they measured) ---------------

let logPath = '';
let failed = false;
const shellLogPath = () => logPath;

beforeEach(context => {
  logPath = join(
    tmpdir(),
    `ah-webui-shell-${context.task.name.replace(/\W+/g, '-')}-${process.pid}.log`,
  );
  appendFileSync(logPath, '');
  failed = false;
  context.onTestFailed(() => {
    failed = true;
  });
});

afterEach(() => {
  if (failed) console.error(`test log: ${logPath} (${statSync(logPath).size} bytes)`);
});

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

  describe('sidebar toggle click semantics (operator, 2026-11-19)', () => {
    afterEach(() => vi.useRealTimers());

    function renderToggle(initial: { visible?: boolean; maximized?: boolean } = {}) {
      vi.useFakeTimers();
      const [visible, setVisible] = createSignal(initial.visible ?? true);
      const [maximized, setMaximized] = createSignal(initial.maximized ?? false);
      const onClick = vi.fn(() => setVisible(v => !v));
      const onMaximizedChange = vi.fn((next: boolean) => setMaximized(next));
      render(() => (
        <TaskDetailsSidebarToggleButton
          side="left"
          label="Toggle the tree"
          active={visible()}
          onClick={onClick}
          maximized={maximized()}
          onMaximizedChange={onMaximizedChange}
        />
      ));
      const toggle = screen.getByTestId('task-details-left-sidebar-toggle');
      // A mouse double click: two clicks (detail 1, 2), then dblclick.
      const doubleClick = () => {
        fireEvent.click(toggle, { detail: 1 });
        fireEvent.click(toggle, { detail: 2 });
        fireEvent.dblClick(toggle, { detail: 2 });
      };
      return { toggle, visible, maximized, onClick, onMaximizedChange, doubleClick };
    }

    it('a single click toggles the visibility once the double-click window has passed', () => {
      const { toggle, visible, onClick, onMaximizedChange } = renderToggle();
      fireEvent.click(toggle, { detail: 1 });
      vi.advanceTimersByTime(SIDEBAR_TOGGLE_DOUBLE_CLICK_MS - 1);
      expect(onClick).not.toHaveBeenCalled();
      vi.advanceTimersByTime(1);
      expect(visible()).toBe(false);
      fireEvent.click(toggle, { detail: 1 });
      vi.advanceTimersByTime(SIDEBAR_TOGGLE_DOUBLE_CLICK_MS);
      expect(visible()).toBe(true);
      expect(onClick).toHaveBeenCalledTimes(2);
      expect(onMaximizedChange).not.toHaveBeenCalled();
    });

    it('a double click maximizes without toggling the visibility', () => {
      const { toggle, visible, maximized, onClick, doubleClick } = renderToggle();
      doubleClick();
      vi.advanceTimersByTime(1000);
      expect(maximized()).toBe(true);
      expect(visible()).toBe(true);
      expect(onClick).not.toHaveBeenCalled();
      expect(toggle.hasAttribute('data-maximized')).toBe(true);
      expect(toggle.getAttribute('aria-pressed')).toBe('true');
    });

    it('a double click on a hidden sidebar shows it, then maximizes it', () => {
      const { visible, maximized, doubleClick } = renderToggle({ visible: false });
      doubleClick();
      vi.advanceTimersByTime(1000);
      expect(visible()).toBe(true);
      expect(maximized()).toBe(true);
    });

    it('maximized, a single click restores the normal width, still visible', () => {
      const { toggle, visible, maximized, onClick } = renderToggle({ maximized: true });
      expect(toggle.getAttribute('aria-label')).toBe(
        'Toggle the tree: click to restore the normal width, double-click or Shift+Enter to hide',
      );
      fireEvent.click(toggle, { detail: 1 });
      vi.advanceTimersByTime(SIDEBAR_TOGGLE_DOUBLE_CLICK_MS);
      expect(maximized()).toBe(false);
      expect(visible()).toBe(true);
      expect(onClick).not.toHaveBeenCalled();
      expect(toggle.getAttribute('aria-label')).toBe(
        'Toggle the tree (double-click or Shift+Enter to maximize)',
      );
    });

    it('maximized, a double click hides it completely, and showing it again is the normal width', () => {
      const { toggle, visible, maximized, doubleClick } = renderToggle({ maximized: true });
      doubleClick();
      vi.advanceTimersByTime(1000);
      expect(maximized()).toBe(false);
      expect(visible()).toBe(false);
      fireEvent.click(toggle, { detail: 1 });
      vi.advanceTimersByTime(SIDEBAR_TOGGLE_DOUBLE_CLICK_MS);
      expect(visible()).toBe(true);
      expect(maximized()).toBe(false);
    });

    it('a slow double click on a maximized sidebar, whose first click already restored it, still hides it', () => {
      const { toggle, visible, maximized } = renderToggle({ maximized: true });
      fireEvent.click(toggle, { detail: 1 });
      vi.advanceTimersByTime(SIDEBAR_TOGGLE_DOUBLE_CLICK_MS + 50);
      expect(maximized()).toBe(false);
      fireEvent.click(toggle, { detail: 2 });
      fireEvent.dblClick(toggle, { detail: 2 });
      vi.advanceTimersByTime(1000);
      expect(visible()).toBe(false);
      expect(maximized()).toBe(false);
    });

    it('toggling one sidebar while the other is maximized restores the other and shows this one', () => {
      vi.useFakeTimers();
      const [left, setLeft] = createSignal(true);
      const [right, setRight] = createSignal(true);
      const [expanded, setExpanded] = createSignal<'left' | 'right' | null>('left');
      render(() => (
        <>
          <TaskDetailsSidebarToggleButton
            side="left"
            active={left()}
            onClick={() => setLeft(v => !v)}
            maximized={expanded() === 'left'}
            otherMaximized={expanded() === 'right'}
            onMaximizedChange={m => setExpanded(m ? 'left' : null)}
          />
          <TaskDetailsSidebarToggleButton
            side="right"
            active={right()}
            onClick={() => setRight(v => !v)}
            maximized={expanded() === 'right'}
            otherMaximized={expanded() === 'left'}
            onMaximizedChange={m => setExpanded(m ? 'right' : null)}
          />
        </>
      ));
      const rightToggle = screen.getByTestId('task-details-right-sidebar-toggle');
      // Hidden behind the left sidebar's full screen, the right one is not pressed.
      expect(rightToggle.getAttribute('aria-pressed')).toBe('false');
      fireEvent.click(rightToggle, { detail: 1 });
      vi.advanceTimersByTime(SIDEBAR_TOGGLE_DOUBLE_CLICK_MS);
      expect(expanded()).toBe(null);
      expect(left()).toBe(true);
      expect(right()).toBe(true);
      expect(rightToggle.getAttribute('aria-pressed')).toBe('true');
      // A hidden right sidebar is shown too.
      setRight(false);
      setExpanded('left');
      fireEvent.click(rightToggle, { detail: 0 });
      expect(expanded()).toBe(null);
      expect(right()).toBe(true);
      // Its double click maximizes it in the left one's place.
      setExpanded('left');
      fireEvent.click(rightToggle, { detail: 1 });
      fireEvent.click(rightToggle, { detail: 2 });
      fireEvent.dblClick(rightToggle, { detail: 2 });
      vi.advanceTimersByTime(1000);
      expect(expanded()).toBe('right');
      expect(left()).toBe(true);
    });

    it('a slow double click, whose first click already ran, still maximizes', () => {
      const { toggle, visible, maximized } = renderToggle();
      fireEvent.click(toggle, { detail: 1 });
      vi.advanceTimersByTime(SIDEBAR_TOGGLE_DOUBLE_CLICK_MS + 50);
      expect(visible()).toBe(false);
      fireEvent.click(toggle, { detail: 2 });
      fireEvent.dblClick(toggle, { detail: 2 });
      vi.advanceTimersByTime(1000);
      expect(visible()).toBe(true);
      expect(maximized()).toBe(true);
    });

    it('Shift+Enter and Shift+Space act as the double click; a keyboard click acts at once', () => {
      const { toggle, visible, maximized, onClick } = renderToggle();
      fireEvent.keyDown(toggle, { key: 'Enter', shiftKey: true });
      expect(maximized()).toBe(true);
      // Maximized, Shift+Space (as a double click) hides it completely.
      fireEvent.keyDown(toggle, { key: ' ', shiftKey: true });
      fireEvent.keyUp(toggle, { key: ' ', shiftKey: true });
      expect(maximized()).toBe(false);
      expect(visible()).toBe(false);
      expect(onClick).toHaveBeenCalledTimes(1);
      // Enter or Space alone activate the button (a click with no detail): no wait.
      fireEvent.click(toggle, { detail: 0 });
      expect(visible()).toBe(true);
      // Maximized, Enter alone restores the normal width.
      fireEvent.keyDown(toggle, { key: 'Enter', shiftKey: true });
      expect(maximized()).toBe(true);
      fireEvent.click(toggle, { detail: 0 });
      expect(maximized()).toBe(false);
      expect(visible()).toBe(true);
    });

    it('turns off the double-tap zoom, so a double tap on a touch screen maximizes', () => {
      const { toggle } = renderToggle();
      expect(toggle.className.split(/\s+/)).toContain('touch-manipulation');
    });

    it('names both actions in its accessible name and tooltip', () => {
      const { toggle, doubleClick } = renderToggle();
      expect(toggle.getAttribute('aria-label')).toBe(
        'Toggle the tree (double-click or Shift+Enter to maximize)',
      );
      expect(toggle.getAttribute('title')).toBe(toggle.getAttribute('aria-label'));
      expect(toggle.getAttribute('aria-keyshortcuts')).toContain('Shift+Enter');
      doubleClick();
      expect(toggle.getAttribute('aria-label')).toBe(
        'Toggle the tree: click to restore the normal width, double-click or Shift+Enter to hide',
      );
    });
  });

  describe('resizable', () => {
    function renderResizable(initial: 'left' | 'right' | null = null) {
      const [expanded, setExpanded] = createSignal<'left' | 'right' | null>(initial);
      const onExpandedChange = vi.fn((side: 'left' | 'right' | null) => setExpanded(side));
      render(() => (
        <TaskDetailsShell
          resizable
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

      // The right sidebar grows as its separator moves left: from the even
      // split it opened at (1440 - 288 - two 4 px handles) / 2 = 572, kept once
      // a sidebar moved.
      const right = screen.getByTestId('task-details-right-resize-handle');
      const files = screen.getByTestId('task-details-files-panel');
      expect(files.style.width).toBe('572px');
      fireEvent.keyDown(right, { key: 'ArrowLeft' });
      expect(files.style.width).toBe('596px');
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

    it('never hides a sidebar the toggle shows by a breakpoint (at 1440 both sit beside the centre)', () => {
      const { onExpandedChange } = renderResizable();
      const list = screen.getByTestId('task-details-task-list-panel');
      const files = screen.getByTestId('task-details-files-panel');
      expect(screen.getByTestId('task-details-shell').dataset['sidebars']).toBe('side-by-side');
      for (const el of [list, files]) {
        expect(el.className).not.toMatch(/(^|\s)hidden(\s|$)|\b(md|lg|xl):flex/);
        expect(el.getAttribute('role')).toBeNull();
      }
      // Widened to the full width (the Files full-width icon), the files show at any width.
      fireEvent.keyDown(screen.getByTestId('task-details-right-resize-handle'), { key: 'Enter' });
      expect(onExpandedChange).toHaveBeenLastCalledWith('right');
      expect(files.classList.contains('hidden')).toBe(false);
      expect(files.style.width).toBe('100%');
    });

    describe('narrow windows (shell-layout.ts, WUI-SH-12)', () => {
      /** jsdom lays nothing out: every element reports this width (the shell's, on mount). */
      function shellWidth(px: number) {
        Object.defineProperty(HTMLElement.prototype, 'clientWidth', {
          configurable: true,
          get: () => px,
        });
      }
      afterEach(() => {
        delete (HTMLElement.prototype as { clientWidth?: number }).clientWidth;
        document.documentElement.style.overflow = '';
      });

      function renderNarrow(
        px: number,
        initial: { left: boolean; right: boolean },
        expanded: 'left' | 'right' | null = null,
      ) {
        shellWidth(px);
        const [left, setLeft] = createSignal(initial.left);
        const [right, setRight] = createSignal(initial.right);
        const onSidebarHide = vi.fn((side: 'left' | 'right', _cause: 'layout') =>
          (side === 'left' ? setLeft : setRight)(false),
        );
        render(() => (
          <>
            <TaskDetailsSidebarToggleButton
              side="right"
              active={right()}
              onClick={() => setRight(v => !v)}
            />
            <TaskDetailsShell
              resizable
              layout={
                new TaskDetailsLayoutVM({
                  initialTaskListVisible: left(),
                  initialFilesVisible: right(),
                })
              }
              onSidebarHide={onSidebarHide}
              expanded={expanded}
              sidebarLabels={{ right: 'Changes' }}
              taskList={<input data-testid="tree-search" />}
              center={<button type="button">Centre action</button>}
              files={
                <>
                  <button type="button" data-testid="files-first">
                    First
                  </button>
                  <button type="button" data-testid="files-last">
                    Last
                  </button>
                </>
              }
            />
          </>
        ));
        return { left, right, setLeft, setRight, onSidebarHide };
      }

      describe('the right sidebar where the even split is too narrow (task-details.md § 3.1, TDP-18)', () => {
        /** The drawn widths: the sidebars' inline widths, the centre what they and the handles leave. */
        function drawnWidths(px: number) {
          const leftPanel = screen.queryByTestId('task-details-task-list-panel');
          const rightPanel = screen.queryByTestId('task-details-files-panel');
          const left = leftPanel ? Number.parseFloat(leftPanel.style.width) : 0;
          const over = rightPanel?.hasAttribute('data-over-centre') ?? false;
          const right = rightPanel ? Number.parseFloat(rightPanel.style.width) : 0;
          const handles = screen.queryAllByRole('separator').length * 4;
          const centre = px - left - handles - (over ? 0 : right);
          const widths = { left, right, centre, over };
          appendFileSync(shellLogPath(), `${px}px: ${JSON.stringify(widths)}\n`);
          return widths;
        }

        it('the_task_page_opens_with_the_right_sidebar_collapsed_at_900', () => {
          const { right, onSidebarHide } = renderNarrow(900, { left: true, right: true });
          // Opened collapsed, for the width: the toggle shows, unpressed.
          expect(onSidebarHide).toHaveBeenCalledWith('right', 'layout');
          expect(right()).toBe(false);
          expect(screen.queryByTestId('task-details-files-panel')).toBeNull();
          const toggle = screen.getByTestId('task-details-right-sidebar-toggle');
          expect(toggle.getAttribute('aria-pressed')).toBe('false');
          expect(drawnWidths(900).centre).toBeGreaterThanOrEqual(360);
          // Opened, it takes what the centre leaves above 360 px, at least 220.
          fireEvent.click(toggle);
          expect(right()).toBe(true);
          const opened = drawnWidths(900);
          expect(opened.right).toBeGreaterThanOrEqual(220);
          expect(opened.centre).toBeGreaterThanOrEqual(360);
          expect(opened.over).toBe(false);
          // The width does not close it again.
          expect(onSidebarHide).toHaveBeenCalledTimes(1);
        });

        it('at 1280 opens both sidebars, the centre and the right one an even split', () => {
          const { right, onSidebarHide } = renderNarrow(1280, { left: true, right: true });
          expect(onSidebarHide).not.toHaveBeenCalled();
          expect(right()).toBe(true);
          const { right: r, centre } = drawnWidths(1280);
          expect(Math.abs(centre - r)).toBeLessThanOrEqual(1);
        });

        it('opened where the centre leaves it under 220 px, it overlays the centre', () => {
          const { right } = renderNarrow(850, { left: true, right: true });
          expect(right()).toBe(false);
          fireEvent.click(screen.getByTestId('task-details-right-sidebar-toggle'));
          const opened = drawnWidths(850);
          // Over the centre at its own minimum; the left sidebar keeps its width.
          expect(opened.over).toBe(true);
          expect(opened.right).toBe(220);
          expect(opened.left).toBe(288);
          expect(opened.centre).toBeGreaterThanOrEqual(360);
          expect(screen.queryByTestId('task-details-right-resize-handle')).toBeNull();
        });

        it.fails(
          'while the right sidebar is over the centre, the left handle widens the left one',
          () => {
            renderNarrow(850, { left: true, right: true });
            fireEvent.click(screen.getByTestId('task-details-right-sidebar-toggle'));
            expect(drawnWidths(850).over).toBe(true);
            const handle = screen.getByTestId('task-details-left-resize-handle');
            const now = Number(handle.getAttribute('aria-valuenow'));
            const max = Number(handle.getAttribute('aria-valuemax'));
            appendFileSync(shellLogPath(), `left handle: now=${now} max=${max}\n`);
            // The sidebar over the centre takes none of the row: the left one
            // may grow to what the centre's minimum leaves.
            expect(now).toBe(288);
            expect(max).toBeGreaterThan(now);
            fireEvent.keyDown(handle, { key: 'ArrowRight' });
            expect(drawnWidths(850).left).toBe(312);
          },
        );

        it.fails(
          'opened with the right sidebar maximized at 900, the width does not close it',
          () => {
            const { right, onSidebarHide } = renderNarrow(
              900,
              { left: true, right: true },
              'right',
            );
            expect(onSidebarHide).not.toHaveBeenCalled();
            expect(right()).toBe(true);
            expect(screen.getByTestId('task-details-files-panel')).toBeTruthy();
          },
        );
      });

      it('below 808 px shows one sidebar at a time: opening one hides the other', () => {
        const { left, right, setLeft, onSidebarHide } = renderNarrow(700, {
          left: false,
          right: true,
        });
        expect(screen.getByTestId('task-details-shell').dataset['sidebars']).toBe('one-at-a-time');
        // Beside the centre, not over it.
        const files = screen.getByTestId('task-details-files-panel');
        expect(files.getAttribute('role')).toBeNull();
        expect(screen.getByTestId('task-details-right-resize-handle')).toBeTruthy();
        setLeft(true);
        expect(onSidebarHide).toHaveBeenLastCalledWith('right', 'layout');
        expect(left()).toBe(true);
        expect(right()).toBe(false);
      });

      it('below 584 px opens a sidebar as a full-screen overlay, modal, closed by Escape', async () => {
        const { right, setRight, onSidebarHide } = renderNarrow(500, {
          left: false,
          right: false,
        });
        expect(screen.getByTestId('task-details-shell').dataset['sidebars']).toBe('overlay');
        const toggle = screen.getByTestId('task-details-right-sidebar-toggle');
        toggle.focus();
        fireEvent.click(toggle);
        expect(right()).toBe(true);
        const files = screen.getByTestId('task-details-files-panel');
        expect(files.getAttribute('role')).toBe('dialog');
        expect(files.getAttribute('aria-modal')).toBe('true');
        expect(files.getAttribute('aria-label')).toBe('Changes');
        expect(files.className).toContain('absolute inset-0');
        // The toggle shows it pressed; no resize handle; the page behind is inert.
        expect(toggle.getAttribute('aria-pressed')).toBe('true');
        expect(screen.queryByTestId('task-details-right-resize-handle')).toBeNull();
        const centre = screen.getByTestId('task-details-activity-panel');
        // Solid sets `inert` as the property (jsdom does not reflect it).
        expect((centre as HTMLElement & { inert?: boolean }).inert).toBe(true);
        expect(centre.getAttribute('aria-hidden')).toBe('true');
        expect(document.documentElement.style.overflow).toBe('hidden');
        // The focus moves to its close button.
        await Promise.resolve();
        const close = screen.getByTestId('task-details-right-overlay-close');
        expect(document.activeElement).toBe(close);
        expect(close.getAttribute('aria-label')).toBe('Close the changes');

        // An Escape typed in a field is the field's.
        fireEvent.keyDown(screen.getByTestId('files-first'), { key: 'Escape' });
        expect(onSidebarHide).toHaveBeenLastCalledWith('right', 'layout');
        expect(right()).toBe(false);
        expect(document.documentElement.style.overflow).toBe('');
        // The focus returns to the toggle that opened it.
        expect(document.activeElement).toBe(toggle);

        // The close button closes it too.
        setRight(true);
        fireEvent.click(screen.getByTestId('task-details-right-overlay-close'));
        expect(right()).toBe(false);
      });

      describe("the width hides sidebars, the user's choice stays (createShownSidebars)", () => {
        /** A ResizeObserver the test drives: `resize(px)` is the window narrowing or widening. */
        function drivenWidth(px: number) {
          shellWidth(px);
          const observers: (() => void)[] = [];
          vi.stubGlobal(
            'ResizeObserver',
            class {
              constructor(callback: () => void) {
                observers.push(callback);
              }
              observe() {}
              disconnect() {}
            },
          );
          return (next: number) => {
            shellWidth(next);
            for (const notify of observers) notify();
          };
        }
        afterEach(() => vi.unstubAllGlobals());

        function renderChosen(px: number, chosen: { left: boolean; right: boolean }) {
          const resize = drivenWidth(px);
          const [leftWant, setLeftWant] = createSignal(chosen.left);
          const [rightWant, setRightWant] = createSignal(chosen.right);
          const saved: string[] = [];
          const sidebars = createShownSidebars(
            [
              leftWant,
              v => {
                setLeftWant(v);
                saved.push(`left:${v}`);
              },
            ],
            [
              rightWant,
              v => {
                setRightWant(v);
                saved.push(`right:${v}`);
              },
            ],
          );
          render(() => (
            <>
              <TaskDetailsSidebarToggleButton
                side="left"
                active={sidebars.left.shown()}
                onClick={() => sidebars.left.set(v => !v)}
              />
              <TaskDetailsShell
                resizable
                layout={
                  new TaskDetailsLayoutVM({
                    initialTaskListVisible: sidebars.left.shown(),
                    initialFilesVisible: sidebars.right.shown(),
                  })
                }
                onSidebarHide={sidebars.onSidebarHide}
                onSidebarsFit={sidebars.onSidebarsFit}
                taskList={<div />}
                center={<div />}
                files={<div />}
              />
            </>
          ));
          return { resize, sidebars, saved, leftWant, rightWant };
        }

        it('narrowing into the overlay width hides both, widening shows them again, nothing saved', () => {
          const { resize, sidebars, saved, leftWant, rightWant } = renderChosen(1600, {
            left: true,
            right: true,
          });
          expect(sidebars.left.shown()).toBe(true);
          expect(sidebars.right.shown()).toBe(true);
          resize(500);
          expect(sidebars.left.shown()).toBe(false);
          expect(sidebars.right.shown()).toBe(false);
          expect([leftWant(), rightWant()]).toEqual([true, true]);
          resize(1600);
          expect(sidebars.left.shown()).toBe(true);
          expect(sidebars.right.shown()).toBe(true);
          expect(saved).toEqual([]);
        });

        it('at a medium width shows one at a time, and widening shows both, nothing saved', () => {
          const { resize, sidebars, saved } = renderChosen(1600, { left: true, right: true });
          resize(700);
          expect(screen.getByTestId('task-details-shell').dataset['sidebars']).toBe(
            'one-at-a-time',
          );
          // The one shown last (the right one) stays.
          expect(sidebars.left.shown()).toBe(false);
          expect(sidebars.right.shown()).toBe(true);
          // Showing the left one with its toggle hides the right one, for the width.
          sidebars.left.set(v => !v);
          expect(sidebars.left.shown()).toBe(true);
          expect(sidebars.right.shown()).toBe(false);
          expect(
            screen.getByTestId('task-details-left-sidebar-toggle').getAttribute('aria-pressed'),
          ).toBe('true');
          resize(1600);
          expect(sidebars.left.shown()).toBe(true);
          expect(sidebars.right.shown()).toBe(true);
          expect(saved.filter(entry => entry.endsWith(':false'))).toEqual([]);
        });

        it("a toggle while the width hides a sidebar shows it, and the user's close is saved", () => {
          const { resize, sidebars, saved } = renderChosen(1600, { left: true, right: false });
          resize(500);
          expect(sidebars.left.shown()).toBe(false);
          sidebars.left.set(v => !v);
          expect(sidebars.left.shown()).toBe(true);
          sidebars.left.set(v => !v);
          expect(sidebars.left.shown()).toBe(false);
          expect(saved).toEqual(['left:true', 'left:false']);
          resize(1600);
          expect(sidebars.left.shown()).toBe(false);
        });

        it.fails(
          'widened once from 900 to 1100, the right sidebar the width collapsed shows again',
          () => {
            const { resize, sidebars, saved, rightWant } = renderChosen(900, {
              left: true,
              right: true,
            });
            expect(sidebars.right.shown()).toBe(false);
            expect(rightWant()).toBe(true);
            // One resize: a maximize or a window snap.
            resize(1100);
            appendFileSync(shellLogPath(), `900>1100 right=${sidebars.right.shown()}\n`);
            expect(sidebars.right.shown()).toBe(true);
            expect(saved).toEqual([]);
          },
        );

        it.fails(
          'narrowing or hiding the left sidebar does not show the right one the width collapsed',
          () => {
            const { resize, sidebars } = renderChosen(960, { left: true, right: true });
            expect(sidebars.right.shown()).toBe(false);
            const handle = screen.getByTestId('task-details-left-resize-handle');
            for (let i = 0; i < 3; i++) fireEvent.keyDown(handle, { key: 'ArrowLeft' });
            expect(screen.getByTestId('task-details-task-list-panel').style.width).toBe('220px');
            appendFileSync(shellLogPath(), `960 after drag right=${sidebars.right.shown()}\n`);
            expect(sidebars.right.shown()).toBe(false);
            sidebars.left.set(false);
            expect(sidebars.right.shown()).toBe(false);
            // The window widening shows it.
            resize(1200);
            expect(sidebars.right.shown()).toBe(true);
          },
        );
      });

      it('keeps the focus inside the overlay (Tab and Shift+Tab wrap)', () => {
        renderNarrow(500, { left: false, right: true });
        const files = screen.getByTestId('task-details-files-panel');
        // jsdom has no layout: every element counts as rendered.
        const rects = vi
          .spyOn(HTMLElement.prototype, 'getClientRects')
          .mockReturnValue([{}] as unknown as DOMRectList);
        const close = screen.getByTestId('task-details-right-overlay-close');
        const last = screen.getByTestId('files-last');
        last.focus();
        fireEvent.keyDown(files, { key: 'Tab' });
        expect(document.activeElement).toBe(close);
        fireEvent.keyDown(files, { key: 'Tab', shiftKey: true });
        expect(document.activeElement).toBe(last);
        rects.mockRestore();
      });
    });

    it('the right sidebar toggle shows and hides the right column (operator, 2026-11-18)', () => {
      // The task page's case: the toggle flips the layout's files visibility. At the
      // operator's widths (a 1280 or 1440 window, or the Storybook canvas inside one,
      // 980 or 1140 px) the column must then appear: before the fix it stayed
      // `hidden xl:flex`, so the toggle changed nothing on screen below 1280 px.
      const [filesVisible, setFilesVisible] = createSignal(false);
      render(() => (
        <>
          <TaskDetailsSidebarToggleButton
            side="right"
            active={filesVisible()}
            onClick={() => setFilesVisible(v => !v)}
          />
          <TaskDetailsShell
            resizable
            layout={new TaskDetailsLayoutVM({ initialFilesVisible: filesVisible() })}
            taskList={<div>Task history</div>}
            center={<div>Agent activity</div>}
            files={<div>Changed files</div>}
          />
        </>
      ));
      expect(screen.queryByTestId('task-details-files-panel')).toBeNull();
      fireEvent.click(screen.getByTestId('task-details-right-sidebar-toggle'));
      const files = screen.getByTestId('task-details-files-panel');
      expect(files.className).not.toMatch(/\bxl:flex/);
      expect(Number.parseFloat(files.style.width)).toBeGreaterThanOrEqual(220);
      fireEvent.click(screen.getByTestId('task-details-right-sidebar-toggle'));
      expect(screen.queryByTestId('task-details-files-panel')).toBeNull();
    });

    it('narrows the sidebars to fit, the right one first, so the centre keeps 360 px', () => {
      // A 1140 px canvas: 288 + 384 + 2 × 4 (the handles) + 360 = 1040 fits.
      expect(
        fitSidebarWidths({
          width: 1140,
          left: 288,
          right: 384,
          leftVisible: true,
          rightVisible: true,
        }),
      ).toEqual({ left: 288, right: 384 });
      // A 980 px canvas (a 1280 window with Storybook's sidebar): the right gives
      // 60 px, so the centre keeps 360 px beside the two 4 px handles.
      expect(
        fitSidebarWidths({
          width: 980,
          left: 288,
          right: 384,
          leftVisible: true,
          rightVisible: true,
        }),
      ).toEqual({ left: 288, right: 324 });
      // Narrower still: both stop at 220.
      expect(
        fitSidebarWidths({
          width: 700,
          left: 288,
          right: 384,
          leftVisible: true,
          rightVisible: true,
        }),
      ).toEqual({ left: 220, right: 220 });
      // A hidden sidebar takes nothing.
      expect(
        fitSidebarWidths({
          width: 980,
          left: 288,
          right: 384,
          leftVisible: false,
          rightVisible: true,
        }),
      ).toEqual({ left: 0, right: 384 });
    });

    it('widens the sidebar to the full width when a drag goes on past its widest', () => {
      const { onExpandedChange, expanded } = renderResizable();
      const left = screen.getByTestId('task-details-left-resize-handle');
      const panel = screen.getByTestId('task-details-task-list-panel');
      // 1440 px, the files at the even split's 572 (kept once dragging starts):
      // the left sidebar stops at 1440 - 572 - 360 - 2 × 4 (the handles) = 500.
      fireEvent.pointerDown(left, { button: 0, clientX: 288, pointerId: 1 });
      for (let x = 328; x <= 568; x += 40)
        fireEvent.pointerMove(window, { clientX: x, pointerId: 1 });
      expect(panel.style.width).toBe('500px');
      expect(onExpandedChange).not.toHaveBeenCalled();
      // The pointer goes on, in small steps, beyond the overshoot.
      for (let x = 608; x <= 648; x += 40)
        fireEvent.pointerMove(window, { clientX: x, pointerId: 1 });
      expect(onExpandedChange).toHaveBeenLastCalledWith('left');
      expect(expanded()).toBe('left');
      fireEvent.pointerUp(window, { pointerId: 1 });
      expect(panel.style.width).toBe('100%');
      expect(panel.style.transition).toContain(
        'var(--motion-duration-fast) var(--motion-ease-out)',
      );
    });

    it('drags from the widths as drawn in a shell too narrow for both sidebars', () => {
      // A 1000 px shell: the files are drawn at 1000 - 288 - 360 - 2 × 4 = 344, not 384.
      const observers: Array<() => void> = [];
      vi.stubGlobal(
        'ResizeObserver',
        class {
          constructor(callback: () => void) {
            observers.push(callback);
          }
          observe() {}
          disconnect() {}
        },
      );
      try {
        const { onExpandedChange, expanded } = renderResizable();
        Object.defineProperty(screen.getByTestId('task-details-shell'), 'clientWidth', {
          configurable: true,
          value: 1000,
        });
        for (const notify of observers) notify();
        const left = screen.getByTestId('task-details-left-resize-handle');
        const panel = screen.getByTestId('task-details-task-list-panel');
        expect(panel.style.width).toBe('288px');
        expect(left.getAttribute('aria-valuemax')).toBe('288');
        // Dragging right never narrows the sidebar, nor widens it to the full
        // width before the overshoot.
        fireEvent.pointerDown(left, { button: 0, clientX: 288, pointerId: 1 });
        for (let x = 308; x <= 358; x += 10) {
          fireEvent.pointerMove(window, { clientX: x, pointerId: 1 });
          expect(panel.style.width).toBe('288px');
        }
        expect(onExpandedChange).not.toHaveBeenCalled();
        fireEvent.pointerMove(window, { clientX: 378, pointerId: 1 });
        expect(expanded()).toBe('left');
        // The rest of the drag leaves the widening's animation on.
        fireEvent.pointerMove(window, { clientX: 398, pointerId: 1 });
        expect(panel.style.transition).toContain(
          'var(--motion-duration-fast) var(--motion-ease-out)',
        );
        fireEvent.pointerUp(window, { pointerId: 1 });
      } finally {
        vi.unstubAllGlobals();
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
