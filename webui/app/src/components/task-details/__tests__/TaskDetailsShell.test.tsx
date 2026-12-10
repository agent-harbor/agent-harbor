/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { mkdirSync, writeFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { randomUUID } from 'node:crypto';

import { afterEach, describe, expect, it, vi } from 'vitest';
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
import { rightSidebarCrowded } from '@agent-harbor/webui-shared/lib/shell-layout';

/** A unique log file for one test; its path goes in the assertion messages. */
function writeTestLog(name: string, lines: string[]): string {
  const logDir = resolve(process.cwd(), '../../target/test-logs/webui');
  mkdirSync(logDir, { recursive: true });
  const path = resolve(logDir, `task-details-shell-${name}-${Date.now()}-${randomUUID()}.log`);
  writeFileSync(path, `${lines.join('\n')}\n`);
  return `log: ${path}`;
}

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

      function renderNarrow(px: number, initial: { left: boolean; right: boolean }) {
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

        function renderChosen(
          px: number,
          chosen: { left: boolean; right: boolean },
          options: { expanded?: 'left' | 'right' } = {},
        ) {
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
                expanded={options.expanded ?? null}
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

        /** The drawn widths: each shown sidebar's `style.width` and the centre's remainder. */
        function widths(shell: number) {
          const px = (id: string) => {
            const el = screen.queryByTestId(id);
            return el ? Number.parseFloat(el.style.width) : 0;
          };
          const left = px('task-details-task-list-panel');
          const right = px('task-details-files-panel');
          const handles = screen.queryAllByRole('separator').length * 4;
          return { left, right, centre: shell - left - right - handles };
        }
        /** What the shell shows: each sidebar's state and an open full-screen overlay. */
        function observed(sidebars: ReturnType<typeof renderChosen>['sidebars'], shell: number) {
          const overlay = document.querySelector('[data-overlay]')?.getAttribute('data-testid');
          return `width=${shell} left=${sidebars.left.shown()} right=${sidebars.right.shown()} overlay=${overlay ?? 'none'} drawn=${JSON.stringify(widths(shell))}`;
        }

        it('the_task_page_opens_with_the_right_sidebar_collapsed_at_900', () => {
          const lines = [
            'shell=900 px, both sidebars chosen, no dragged widths; then 850 px and 1280 px',
            'expected=the right starts collapsed; opened, 244 px beside a 360 px centre; at 850 still beside it; at 1280 an even split',
          ];
          const { resize, sidebars, saved } = renderChosen(900, { left: true, right: true });
          lines.push(observed(sidebars, 900));
          const log = writeTestLog('right-collapsed-at-900', lines);
          // The even split would leave the centre under 360 px: the right starts collapsed.
          expect(sidebars.right.shown(), log).toBe(false);
          expect(sidebars.left.shown(), log).toBe(true);
          expect(widths(900), log).toEqual({ left: 288, right: 0, centre: 608 });
          // Opened, it takes what the centre leaves above 360 px.
          sidebars.right.set(v => !v);
          lines.push(observed(sidebars, 900));
          expect(widths(900), writeTestLog('right-collapsed-at-900-open', lines)).toEqual({
            left: 288,
            right: 244,
            centre: 360,
          });
          // Narrower, it stays beside the centre, which keeps its minimum: the
          // left sidebar narrows, nothing covers the centre (TDP-AREQ10).
          resize(850);
          lines.push(observed(sidebars, 850));
          const narrow = writeTestLog('right-collapsed-at-900-850', lines);
          expect(sidebars.right.shown(), narrow).toBe(true);
          expect(widths(850), narrow).toEqual({ left: 262, right: 220, centre: 360 });
          // Widened, the even split; only the user's opening was saved.
          resize(1280);
          lines.push(observed(sidebars, 1280), `saved=${JSON.stringify(saved)}`);
          const wide = writeTestLog('right-collapsed-at-900-1280', lines);
          const drawn = widths(1280);
          expect(Math.abs(drawn.right - drawn.centre), wide).toBeLessThanOrEqual(1);
          expect(saved, wide).toEqual(['right:true']);
        });

        it('at 1280 px opens both sidebars, the centre and the right sidebar equal (control)', () => {
          const { sidebars } = renderChosen(1280, { left: true, right: true });
          const log = writeTestLog('right-collapsed-control-1280', [observed(sidebars, 1280)]);
          expect([sidebars.left.shown(), sidebars.right.shown()], log).toEqual([true, true]);
          const { right, centre } = widths(1280);
          expect(Math.abs(right - centre), log).toBeLessThanOrEqual(1);
        });

        it('the crowded width ends where the even split leaves the centre 360 px (1014 / 1015 px)', () => {
          const lines = [
            'left 288 px: the right room 1015 - 288 - 8 = 719, its even split 359 / 360',
          ];
          lines.push(
            ...[1014, 1015].map(
              w =>
                `${w}: crowded=${rightSidebarCrowded({ width: w, left: 288, leftVisible: true })}`,
            ),
          );
          const { sidebars } = renderChosen(1015, { left: true, right: true });
          lines.push(observed(sidebars, 1015));
          cleanup();
          const narrower = renderChosen(1014, { left: true, right: true });
          lines.push(observed(narrower.sidebars, 1014));
          const log = writeTestLog('right-collapsed-boundary', lines);
          expect(rightSidebarCrowded({ width: 1014, left: 288, leftVisible: true }), log).toBe(
            true,
          );
          expect(rightSidebarCrowded({ width: 1015, left: 288, leftVisible: true }), log).toBe(
            false,
          );
          // Without the left sidebar the right one has the room of the shell.
          expect(rightSidebarCrowded({ width: 1014, left: 288, leftVisible: false }), log).toBe(
            false,
          );
          expect(sidebars.right.shown(), log).toBe(true);
          expect(narrower.sidebars.right.shown(), log).toBe(false);
        });

        it('a window widened past the crowded width shows the right sidebar the width hid', () => {
          const { resize, sidebars, saved } = renderChosen(900, { left: true, right: true });
          const lines = [observed(sidebars, 900)];
          resize(1280);
          lines.push(observed(sidebars, 1280), `saved=${JSON.stringify(saved)}`);
          const log = writeTestLog('right-collapsed-widened', lines);
          expect(lines[0], log).toContain('right=false');
          expect(sidebars.right.shown(), log).toBe(true);
          expect(saved, log).toEqual([]);
        });

        it('narrowing from the crowded width into the overlay width shows the page alone', () => {
          const { resize, sidebars, saved } = renderChosen(950, { left: true, right: true });
          const lines = [observed(sidebars, 950)];
          resize(500);
          lines.push(observed(sidebars, 500), `saved=${JSON.stringify(saved)}`);
          const log = writeTestLog('right-collapsed-into-overlay', lines);
          expect([sidebars.left.shown(), sidebars.right.shown()], log).toEqual([false, false]);
          expect(document.querySelector('[data-overlay]'), log).toBeNull();
          expect(saved, log).toEqual([]);
        });

        it('narrowing from the crowded width to one at a time keeps the left sidebar the user opened', () => {
          const { resize, sidebars, saved } = renderChosen(950, { left: true, right: true });
          // The user closes and reopens the left sidebar: it is the one shown last.
          sidebars.left.set(false);
          sidebars.left.set(true);
          const lines = [observed(sidebars, 950)];
          resize(700);
          lines.push(observed(sidebars, 700), `saved=${JSON.stringify(saved)}`);
          const log = writeTestLog('right-collapsed-one-at-a-time', lines);
          expect([sidebars.left.shown(), sidebars.right.shown()], log).toEqual([true, false]);
        });

        it('a maximized right sidebar at a crowded width stays shown', () => {
          const { sidebars } = renderChosen(
            900,
            { left: true, right: true },
            { expanded: 'right' },
          );
          const panel = screen.queryByTestId('task-details-files-panel');
          const log = writeTestLog('right-collapsed-maximized', [
            observed(sidebars, 900),
            `files width=${panel?.style.width ?? 'absent'}`,
          ]);
          expect(sidebars.right.shown(), log).toBe(true);
          expect(panel?.style.width, log).toBe('100%');
        });

        it("the left sidebar's toggle and drag leave the right sidebar as the user set it", () => {
          const { sidebars } = renderChosen(1000, { left: true, right: true });
          const lines = [observed(sidebars, 1000)];
          // Crowded: the right starts collapsed; the user opens it.
          sidebars.right.set(true);
          // Closing and reopening the left changes the right's room, not the window.
          sidebars.left.set(false);
          sidebars.left.set(true);
          lines.push(observed(sidebars, 1000));
          const handle = screen.getByTestId('task-details-left-resize-handle');
          fireEvent.keyDown(handle, { key: 'ArrowLeft' });
          fireEvent.keyDown(handle, { key: 'ArrowLeft' });
          fireEvent.keyDown(handle, { key: 'ArrowRight' });
          fireEvent.keyDown(handle, { key: 'ArrowRight' });
          fireEvent.keyDown(handle, { key: 'ArrowRight' });
          lines.push(observed(sidebars, 1000));
          const log = writeTestLog('right-collapsed-left-moves', lines);
          expect(lines[0], log).toContain('right=false');
          expect(sidebars.right.shown(), log).toBe(true);
        });

        it('a right sidebar the user resized stays open when the window narrows into the crowded width', () => {
          const { resize, sidebars } = renderChosen(1280, { left: true, right: true });
          const handle = screen.getByTestId('task-details-right-resize-handle');
          // Narrower than the even split: the user's width.
          for (let i = 0; i < 6; i += 1) fireEvent.keyDown(handle, { key: 'ArrowRight' });
          const lines = [observed(sidebars, 1280)];
          resize(1000);
          lines.push(observed(sidebars, 1000));
          const log = writeTestLog('right-collapsed-resized', lines);
          expect(sidebars.right.shown(), log).toBe(true);
          expect(widths(1000).centre, log).toBeGreaterThanOrEqual(360);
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
