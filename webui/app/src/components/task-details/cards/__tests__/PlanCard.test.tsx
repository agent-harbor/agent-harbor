/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * M0.6: PlanCard Component Tests
 *
 * Comprehensive test suite for the PlanCard component covering:
 * - Status icons display (pending, in_progress, completed)
 * - Status colors and styling
 * - Priority emphasis
 * - Progress bar
 * - Update badge
 * - Copy functionality
 * - Dimmed styling
 */

import { describe, it, expect, vi, afterEach } from 'vitest';
import { render, screen, cleanup, fireEvent } from '@solidjs/testing-library';

import {
  PlanCard,
  type PlanEntry,
} from '@agent-harbor/webui-shared/components/task-details/cards/PlanCard';

describe('M0.6: PlanCard Component Tests', () => {
  afterEach(() => {
    cleanup();
  });

  describe('Basic Rendering', () => {
    it('renders plan entries', () => {
      const entries: PlanEntry[] = [
        { content: 'First task', status: 'pending' },
        { content: 'Second task', status: 'in_progress' },
        { content: 'Third task', status: 'completed' },
      ];

      render(() => <PlanCard entries={entries} timestamp="10:30:00" />);

      const card = screen.getByTestId('activity-card');
      expect(card).toBeTruthy();

      expect(screen.getByTestId('plan-entry-0')).toBeTruthy();
      expect(screen.getByTestId('plan-entry-1')).toBeTruthy();
      expect(screen.getByTestId('plan-entry-2')).toBeTruthy();
    });

    it('renders empty state when no entries', () => {
      render(() => <PlanCard entries={[]} timestamp="10:30:00" />);

      const emptyState = screen.getByTestId('plan-empty-state');
      expect(emptyState).toBeTruthy();
      expect(emptyState.textContent).toContain('No plan items');
    });

    it('applies dimmed styling when isDimmed is true', () => {
      const entries: PlanEntry[] = [{ content: 'Test task', status: 'pending' }];

      render(() => <PlanCard entries={entries} timestamp="10:30:00" isDimmed={true} />);

      const card = screen.getByTestId('activity-card');
      // FEED-40: dimmed by its text colour and faded fills, never by an opacity on the card.
      expect(card.hasAttribute('data-dimmed')).toBe(true);
      expect(card.className).not.toMatch(/(^|\s)opacity-/);
    });
  });

  describe('Status Icons', () => {
    it('shows empty circle for pending status', () => {
      const entries: PlanEntry[] = [{ content: 'Pending task', status: 'pending' }];

      render(() => <PlanCard entries={entries} timestamp="10:30:00" />);

      const icon = screen.getByTestId('plan-entry-icon-0');
      expect(icon.textContent).toBe('○');
    });

    it('shows filled circle for in_progress status', () => {
      const entries: PlanEntry[] = [{ content: 'In progress task', status: 'in_progress' }];

      render(() => <PlanCard entries={entries} timestamp="10:30:00" />);

      const icon = screen.getByTestId('plan-entry-icon-0');
      expect(icon.textContent).toBe('●');
    });

    it('shows checkmark for completed status', () => {
      const entries: PlanEntry[] = [{ content: 'Completed task', status: 'completed' }];

      render(() => <PlanCard entries={entries} timestamp="10:30:00" />);

      const icon = screen.getByTestId('plan-entry-icon-0');
      expect(icon.textContent).toBe('✓');
    });
  });

  describe('Status Colors', () => {
    it('applies gray color for pending status', () => {
      const entries: PlanEntry[] = [{ content: 'Pending task', status: 'pending' }];

      render(() => <PlanCard entries={entries} timestamp="10:30:00" />);

      const icon = screen.getByTestId('plan-entry-icon-0');
      expect(icon.classList.contains('text-muted')).toBe(true);
    });

    it('applies cyan color for in_progress status', () => {
      const entries: PlanEntry[] = [{ content: 'In progress task', status: 'in_progress' }];

      render(() => <PlanCard entries={entries} timestamp="10:30:00" />);

      const icon = screen.getByTestId('plan-entry-icon-0');
      expect(icon.classList.contains('text-brand-primary')).toBe(true);
    });

    it('applies green color for completed status', () => {
      const entries: PlanEntry[] = [{ content: 'Completed task', status: 'completed' }];

      render(() => <PlanCard entries={entries} timestamp="10:30:00" />);

      const icon = screen.getByTestId('plan-entry-icon-0');
      expect(icon.classList.contains('text-status-success')).toBe(true);
    });
  });

  describe('In Progress Styling', () => {
    it('has bold styling for in_progress items', () => {
      const entries: PlanEntry[] = [{ content: 'In progress task', status: 'in_progress' }];

      render(() => <PlanCard entries={entries} timestamp="10:30:00" />);

      const icon = screen.getByTestId('plan-entry-icon-0');
      expect(icon.classList.contains('font-bold')).toBe(true);
    });

    it('has pulse animation for in_progress items', () => {
      const entries: PlanEntry[] = [{ content: 'In progress task', status: 'in_progress' }];

      render(() => <PlanCard entries={entries} timestamp="10:30:00" />);

      const icon = screen.getByTestId('plan-entry-icon-0');
      expect(icon.classList.contains('animate-pulse')).toBe(true);
    });

    it('shows "Active" badge for in_progress items', () => {
      const entries: PlanEntry[] = [{ content: 'In progress task', status: 'in_progress' }];

      render(() => <PlanCard entries={entries} timestamp="10:30:00" />);

      const badge = screen.getByTestId('plan-entry-active-badge-0');
      expect(badge).toBeTruthy();
      expect(badge.textContent).toBe('Active');
    });

    it('does not show "Active" badge for non-in_progress items', () => {
      const entries: PlanEntry[] = [
        { content: 'Pending task', status: 'pending' },
        { content: 'Completed task', status: 'completed' },
      ];

      render(() => <PlanCard entries={entries} timestamp="10:30:00" />);

      expect(screen.queryByTestId('plan-entry-active-badge-0')).toBeFalsy();
      expect(screen.queryByTestId('plan-entry-active-badge-1')).toBeFalsy();
    });
  });

  describe('Completed Styling', () => {
    it('applies strikethrough for completed items', () => {
      const entries: PlanEntry[] = [{ content: 'Completed task', status: 'completed' }];

      render(() => <PlanCard entries={entries} timestamp="10:30:00" />);

      const content = screen.getByTestId('plan-entry-content-0');
      expect(content.classList.contains('line-through')).toBe(true);
    });

    it('applies muted color for completed items', () => {
      const entries: PlanEntry[] = [{ content: 'Completed task', status: 'completed' }];

      render(() => <PlanCard entries={entries} timestamp="10:30:00" />);

      const content = screen.getByTestId('plan-entry-content-0');
      expect(content.classList.contains('text-muted')).toBe(true);
    });
  });

  describe('Priority Display', () => {
    it('shows priority indicator for high priority', () => {
      const entries: PlanEntry[] = [
        { content: 'High priority task', status: 'pending', priority: 'high' },
      ];

      render(() => <PlanCard entries={entries} timestamp="10:30:00" />);

      const indicator = screen.getByTestId('plan-entry-priority-0');
      expect(indicator).toBeTruthy();
      expect(indicator.textContent).toBe('!');
    });

    it('does not show priority indicator for medium/low priority', () => {
      const entries: PlanEntry[] = [
        { content: 'Medium priority task', status: 'pending', priority: 'medium' },
        { content: 'Low priority task', status: 'pending', priority: 'low' },
      ];

      render(() => <PlanCard entries={entries} timestamp="10:30:00" />);

      expect(screen.queryByTestId('plan-entry-priority-0')).toBeFalsy();
      expect(screen.queryByTestId('plan-entry-priority-1')).toBeFalsy();
    });

    it('applies special background for high priority items', () => {
      const entries: PlanEntry[] = [
        { content: 'High priority task', status: 'pending', priority: 'high' },
      ];

      render(() => <PlanCard entries={entries} timestamp="10:30:00" />);

      const entry = screen.getByTestId('plan-entry-0');
      expect(entry.classList.contains('bg-status-waiting/10')).toBe(true);
    });

    it('does not show priority indicator for completed high priority items', () => {
      const entries: PlanEntry[] = [
        { content: 'Completed high priority', status: 'completed', priority: 'high' },
      ];

      render(() => <PlanCard entries={entries} timestamp="10:30:00" />);

      expect(screen.queryByTestId('plan-entry-priority-0')).toBeFalsy();
    });
  });

  describe('Progress Bar', () => {
    it('shows progress bar when there are entries', () => {
      const entries: PlanEntry[] = [
        { content: 'Task 1', status: 'completed' },
        { content: 'Task 2', status: 'pending' },
      ];

      render(() => <PlanCard entries={entries} timestamp="10:30:00" />);

      const progress = screen.getByTestId('plan-progress');
      expect(progress).toBeTruthy();
    });

    it('does not show progress bar when no entries', () => {
      render(() => <PlanCard entries={[]} timestamp="10:30:00" />);

      expect(screen.queryByTestId('plan-progress')).toBeFalsy();
    });

    it('shows correct progress count', () => {
      const entries: PlanEntry[] = [
        { content: 'Task 1', status: 'completed' },
        { content: 'Task 2', status: 'completed' },
        { content: 'Task 3', status: 'pending' },
        { content: 'Task 4', status: 'in_progress' },
      ];

      render(() => <PlanCard entries={entries} timestamp="10:30:00" />);

      const progress = screen.getByTestId('plan-progress');
      expect(progress.textContent).toContain('2/4');
      expect(progress.textContent).toContain('50%');
    });

    it('shows 100% when all completed', () => {
      const entries: PlanEntry[] = [
        { content: 'Task 1', status: 'completed' },
        { content: 'Task 2', status: 'completed' },
      ];

      render(() => <PlanCard entries={entries} timestamp="10:30:00" />);

      const progress = screen.getByTestId('plan-progress');
      expect(progress.textContent).toContain('100%');
    });

    it('progress bar has green color when 100%', () => {
      const entries: PlanEntry[] = [{ content: 'Task 1', status: 'completed' }];

      render(() => <PlanCard entries={entries} timestamp="10:30:00" />);

      const fill = screen.getByTestId('progress-bar-fill');
      expect(fill.classList.contains('bg-status-success')).toBe(true);
    });

    it('progress bar has cyan color when not 100%', () => {
      const entries: PlanEntry[] = [
        { content: 'Task 1', status: 'completed' },
        { content: 'Task 2', status: 'pending' },
      ];

      render(() => <PlanCard entries={entries} timestamp="10:30:00" />);

      const fill = screen.getByTestId('progress-bar-fill');
      expect(fill.classList.contains('bg-brand-primary')).toBe(true);
    });
  });

  describe('Update Badge', () => {
    it('shows update badge when isUpdate is true', () => {
      const entries: PlanEntry[] = [{ content: 'Task 1', status: 'pending' }];

      render(() => <PlanCard entries={entries} isUpdate={true} timestamp="10:30:00" />);

      const badge = screen.getByTestId('plan-update-badge');
      expect(badge).toBeTruthy();
      expect(badge.textContent).toContain('Plan updated');
    });

    it('does not show update badge when isUpdate is false', () => {
      const entries: PlanEntry[] = [{ content: 'Task 1', status: 'pending' }];

      render(() => <PlanCard entries={entries} isUpdate={false} timestamp="10:30:00" />);

      expect(screen.queryByTestId('plan-update-badge')).toBeFalsy();
    });

    it('shows "Plan Updated" title when isUpdate is true', () => {
      const entries: PlanEntry[] = [{ content: 'Task 1', status: 'pending' }];

      render(() => <PlanCard entries={entries} isUpdate={true} timestamp="10:30:00" />);

      const title = screen.getByTestId('card-title');
      expect(title.textContent).toBe('Plan Updated');
    });

    it('shows "Agent Plan" title when isUpdate is false', () => {
      const entries: PlanEntry[] = [{ content: 'Task 1', status: 'pending' }];

      render(() => <PlanCard entries={entries} isUpdate={false} timestamp="10:30:00" />);

      const title = screen.getByTestId('card-title');
      expect(title.textContent).toBe('Agent Plan');
    });
  });

  describe('Copy Functionality', () => {
    it('copies entries in checkbox format', async () => {
      const writeText = vi.fn().mockResolvedValue(undefined);
      Object.assign(navigator, {
        clipboard: { writeText },
      });

      const entries: PlanEntry[] = [
        { content: 'Completed task', status: 'completed' },
        { content: 'Pending task', status: 'pending' },
        { content: 'High priority task', status: 'pending', priority: 'high' },
      ];

      render(() => <PlanCard entries={entries} timestamp="10:30:00" />);

      const copyButton = screen.getByTestId('card-copy-button');
      await fireEvent.click(copyButton);

      expect(writeText).toHaveBeenCalled();
      const copiedText = writeText.mock.calls[0]?.[0] as string;
      expect(copiedText).toContain('[x] Completed task');
      expect(copiedText).toContain('[ ] Pending task');
      expect(copiedText).toContain('[ ] High priority task (!)');
    });
  });

  describe('Data Attributes', () => {
    it('sets data-status attribute on entries', () => {
      const entries: PlanEntry[] = [
        { content: 'Pending task', status: 'pending' },
        { content: 'In progress task', status: 'in_progress' },
        { content: 'Completed task', status: 'completed' },
      ];

      render(() => <PlanCard entries={entries} timestamp="10:30:00" />);

      expect(screen.getByTestId('plan-entry-0').getAttribute('data-status')).toBe('pending');
      expect(screen.getByTestId('plan-entry-1').getAttribute('data-status')).toBe('in_progress');
      expect(screen.getByTestId('plan-entry-2').getAttribute('data-status')).toBe('completed');
    });

    it('sets data-priority attribute on entries', () => {
      const entries: PlanEntry[] = [
        { content: 'High priority', status: 'pending', priority: 'high' },
        { content: 'No priority', status: 'pending' },
      ];

      render(() => <PlanCard entries={entries} timestamp="10:30:00" />);

      expect(screen.getByTestId('plan-entry-0').getAttribute('data-priority')).toBe('high');
      expect(screen.getByTestId('plan-entry-1').getAttribute('data-priority')).toBeNull();
    });
  });

  describe('Styling', () => {
    it('applies Agent Harbor design system colors', () => {
      const entries: PlanEntry[] = [{ content: 'Task 1', status: 'pending' }];

      render(() => <PlanCard entries={entries} timestamp="10:30:00" />);

      const card = screen.getByTestId('activity-card');
      expect(card.tagName).toBe('ARTICLE');
      expect(card.getAttribute('data-card-type')).toBe('plan');
    });
  });

  describe('Accessibility', () => {
    it('has proper card aria-label', () => {
      const entries: PlanEntry[] = [{ content: 'Task 1', status: 'pending' }];

      render(() => <PlanCard entries={entries} timestamp="10:30:00" />);

      const card = screen.getByTestId('activity-card');
      expect(card.getAttribute('aria-label')).toContain('plan');
    });

    it('progress bar has proper ARIA attributes', () => {
      const entries: PlanEntry[] = [
        { content: 'Task 1', status: 'completed' },
        { content: 'Task 2', status: 'pending' },
      ];

      render(() => <PlanCard entries={entries} timestamp="10:30:00" />);

      const fill = screen.getByTestId('progress-bar-fill');
      expect(fill.getAttribute('role')).toBe('progressbar');
      expect(fill.getAttribute('aria-valuenow')).toBe('1');
      expect(fill.getAttribute('aria-valuemin')).toBe('0');
      expect(fill.getAttribute('aria-valuemax')).toBe('2');
    });
  });

  // ---------------------------------------------------------------------------
  // M3.1 Verification Tests - Plan Card
  // ---------------------------------------------------------------------------

  describe('M3.1 Verification Tests', () => {
    /**
     * M3.1 Verification: test_plan_card_vm_entry_status
     *
     * Verifies that PlanCard correctly renders entries with different statuses:
     * - pending: Empty circle (○)
     * - in_progress: Filled circle (●) with cyan color and pulse animation
     * - completed: Checkmark (✓) with green color
     *
     * This is a component-level test that verifies the View layer correctly
     * displays the status values from the ViewModel.
     */
    it('test_plan_card_vm_entry_status: renders all status types correctly', () => {
      const entries: PlanEntry[] = [
        { content: 'Pending task', status: 'pending' },
        { content: 'In progress task', status: 'in_progress' },
        { content: 'Completed task', status: 'completed' },
      ];

      render(() => <PlanCard entries={entries} timestamp="10:30:00" />);

      // Verify pending entry
      const pendingEntry = screen.getByTestId('plan-entry-0');
      expect(pendingEntry.getAttribute('data-status')).toBe('pending');
      const pendingIcon = screen.getByTestId('plan-entry-icon-0');
      expect(pendingIcon.textContent).toBe('○');

      // Verify in_progress entry
      const inProgressEntry = screen.getByTestId('plan-entry-1');
      expect(inProgressEntry.getAttribute('data-status')).toBe('in_progress');
      const inProgressIcon = screen.getByTestId('plan-entry-icon-1');
      expect(inProgressIcon.textContent).toBe('●');
      expect(inProgressIcon.classList.contains('text-brand-primary')).toBe(true);

      // Verify completed entry
      const completedEntry = screen.getByTestId('plan-entry-2');
      expect(completedEntry.getAttribute('data-status')).toBe('completed');
      const completedIcon = screen.getByTestId('plan-entry-icon-2');
      expect(completedIcon.textContent).toBe('✓');
      expect(completedIcon.classList.contains('text-status-success')).toBe(true);
    });

    /**
     * M3.1 Verification: test_plan_card_status_icons
     *
     * Verifies the correct icons are displayed for each status:
     * - pending: ○ (empty circle) - gray color
     * - in_progress: ● (filled circle) - cyan color with pulse animation
     * - completed: ✓ (checkmark) - green color
     *
     * These icons provide immediate visual feedback about task progress.
     */
    it('test_plan_card_status_icons: displays correct icons for each status', () => {
      // Test pending icon
      render(() => (
        <PlanCard entries={[{ content: 'Task', status: 'pending' }]} timestamp="10:30:00" />
      ));

      let icon = screen.getByTestId('plan-entry-icon-0');
      expect(icon.textContent).toBe('○');
      expect(icon.classList.contains('text-muted')).toBe(true);

      cleanup();

      // Test in_progress icon
      render(() => (
        <PlanCard entries={[{ content: 'Task', status: 'in_progress' }]} timestamp="10:30:00" />
      ));

      icon = screen.getByTestId('plan-entry-icon-0');
      expect(icon.textContent).toBe('●');
      expect(icon.classList.contains('text-brand-primary')).toBe(true);
      expect(icon.classList.contains('animate-pulse')).toBe(true);
      expect(icon.classList.contains('font-bold')).toBe(true);

      cleanup();

      // Test completed icon
      render(() => (
        <PlanCard entries={[{ content: 'Task', status: 'completed' }]} timestamp="10:30:00" />
      ));

      icon = screen.getByTestId('plan-entry-icon-0');
      expect(icon.textContent).toBe('✓');
      expect(icon.classList.contains('text-status-success')).toBe(true);
    });

    /**
     * M3.1 Verification: test_plan_card_incremental_update
     *
     * Verifies that when isUpdate=true, the PlanCard displays:
     * 1. "Plan Updated" as the title instead of "Agent Plan"
     * 2. An update badge indicating this is an incremental update
     *
     * This helps users distinguish between a new plan and updates to an existing plan.
     */
    it('test_plan_card_incremental_update: shows update indicators when isUpdate is true', () => {
      const entries: PlanEntry[] = [
        { content: 'Original task', status: 'completed' },
        { content: 'New task added', status: 'in_progress' },
      ];

      render(() => <PlanCard entries={entries} isUpdate={true} timestamp="10:30:00" />);

      // Should show "Plan Updated" title
      const title = screen.getByTestId('card-title');
      expect(title.textContent).toBe('Plan Updated');

      // Should have update badge
      const updateBadge = screen.getByTestId('plan-update-badge');
      expect(updateBadge).toBeTruthy();
      expect(updateBadge.textContent).toContain('Plan updated');
    });

    /**
     * Additional test: New plan without update flag
     *
     * Verifies that when isUpdate is false or not set, the PlanCard displays:
     * 1. "Agent Plan" as the title
     * 2. No update badge
     */
    it('test_plan_card_new_plan: shows standard title when isUpdate is false', () => {
      const entries: PlanEntry[] = [
        { content: 'Task 1', status: 'pending' },
        { content: 'Task 2', status: 'pending' },
      ];

      render(() => <PlanCard entries={entries} isUpdate={false} timestamp="10:30:00" />);

      // Should show "Agent Plan" title
      const title = screen.getByTestId('card-title');
      expect(title.textContent).toBe('Agent Plan');

      // Should not have update badge
      const updateBadge = screen.queryByTestId('plan-update-badge');
      expect(updateBadge).toBeFalsy();
    });

    /**
     * Additional test: Active badge for in_progress items
     *
     * Verifies that in_progress items display an "Active" badge
     * to highlight the currently executing task.
     */
    it('test_plan_card_active_badge: shows Active badge for in_progress items', () => {
      const entries: PlanEntry[] = [
        { content: 'Completed task', status: 'completed' },
        { content: 'Active task', status: 'in_progress' },
        { content: 'Pending task', status: 'pending' },
      ];

      render(() => <PlanCard entries={entries} timestamp="10:30:00" />);

      // Completed task should not have Active badge
      expect(screen.queryByTestId('plan-entry-active-badge-0')).toBeFalsy();

      // In progress task should have Active badge
      const activeBadge = screen.getByTestId('plan-entry-active-badge-1');
      expect(activeBadge).toBeTruthy();
      expect(activeBadge.textContent).toBe('Active');

      // Pending task should not have Active badge
      expect(screen.queryByTestId('plan-entry-active-badge-2')).toBeFalsy();
    });
  });
});
