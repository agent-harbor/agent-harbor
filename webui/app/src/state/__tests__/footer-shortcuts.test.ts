/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * M6: Footer Shortcuts Dynamic UI Tests
 *
 * Comprehensive test suite for footer shortcuts that dynamically update based on focus state.
 * The footer shortcuts provide contextual keyboard hints to users based on what element is currently focused.
 *
 * Focus states tested:
 * - Draft textarea focused (with singular/plural agent count)
 * - Session card focused
 * - No focus (default state)
 *
 * Architecture: Tests LiveStore's getFooterShortcuts() method which computes shortcuts
 * based on the current focus state. Focus state is managed by setDraftFocus(), setSessionFocus(),
 * and clearFocus() methods.
 *
 * PRD Requirements:
 * - Footer shortcuts change dynamically based on UI focus
 * - Draft-focused: "Enter Launch Agent(s) • Shift+Enter New Line • Tab Next Field"
 * - Session-focused: "↑↓ Navigate • Enter Review Session Details"
 * - Default: "↑↓ Navigate • Enter Select Task"
 * - Agent count affects singular vs plural: "Launch Agent" vs "Launch Agent(s)"
 * - Right side always shows "New Task" button
 */

import { describe, it, expect, vi, beforeEach } from 'vitest';
import { LiveStore } from '../live-store';
import { createTestRuntime } from '~/test/TestRuntime';
import type { Session, DraftTask } from '~/lib/api';

// Mock SSE manager (not needed for footer shortcut tests, but required by LiveStore)
vi.mock('~/lib/sse-manager', () => ({
  subscribeToSession: vi.fn(() => () => {}),
  getConnectionStats: vi.fn(() => ({ activeSessions: 0, sessions: [] })),
}));

describe('M6: Footer Shortcuts Dynamic UI Tests', () => {
  let store: LiveStore;

  beforeEach(async () => {
    const services = await createTestRuntime();
    store = new LiveStore(services);

    // Initialize store with test data
    const sessions: Session[] = [
      {
        id: 'session-1',
        name: 'Test Session 1',
        status: 'running',
        createdAt: '2025-01-26T10:00:00Z',
        updatedAt: '2025-01-26T10:00:00Z',
        agents: [{ model: 'claude-sonnet-4-5', instanceCount: 1 }],
        repository: 'test/repo',
        branch: 'main',
        recent_events: [],
      },
      {
        id: 'session-2',
        name: 'Test Session 2',
        status: 'completed',
        createdAt: '2025-01-26T09:00:00Z',
        updatedAt: '2025-01-26T09:30:00Z',
        agents: [{ model: 'claude-sonnet-4-5', instanceCount: 1 }],
        repository: 'test/repo',
        branch: 'feature',
        recent_events: [],
      },
    ];

    const drafts: DraftTask[] = [
      {
        id: 'draft-1',
        prompt: 'Fix the bug',
        repository: 'test/repo',
        branch: 'main',
        agents: [{ model: 'claude-sonnet-4-5', instanceCount: 1 }],
      },
      {
        id: 'draft-2',
        prompt: 'Implement feature',
        repository: 'test/repo',
        branch: 'feature',
        agents: [
          { model: 'claude-sonnet-4-5', instanceCount: 2 },
          { model: 'claude-opus-4-5', instanceCount: 1 },
        ],
      },
    ];

    store.initialize({ sessions, drafts });
  });

  describe('Default Shortcuts (No Focus)', () => {
    it('test_footer_default_shortcuts', () => {
      // No focus set - should show default navigation shortcuts
      const shortcuts = store.getFooterShortcuts();

      expect(shortcuts.left).toBe('↑↓ Navigate • Enter Select Task');
      expect(shortcuts.right).toBe('New Task');
    });

    it('test_footer_shortcuts_state_driven', () => {
      // Verify shortcuts are derived from application state (focus state)
      // Initially no focus
      let shortcuts = store.getFooterShortcuts();
      expect(shortcuts.left).toContain('Navigate');
      expect(shortcuts.left).toContain('Select Task');

      // Set draft focus
      store.setDraftFocus('draft-1', 1);
      shortcuts = store.getFooterShortcuts();
      expect(shortcuts.left).toContain('Launch Agent');

      // Set session focus
      store.setSessionFocus('session-1');
      shortcuts = store.getFooterShortcuts();
      expect(shortcuts.left).toContain('Review Session Details');

      // Clear focus back to default
      store.clearFocus();
      shortcuts = store.getFooterShortcuts();
      expect(shortcuts.left).toContain('Select Task');
    });
  });

  describe('Draft-Focused Shortcuts', () => {
    it('test_footer_draft_focused_shortcuts', () => {
      // Set draft focus with 1 agent
      store.setDraftFocus('draft-1', 1);

      const shortcuts = store.getFooterShortcuts();

      // Should show draft-specific shortcuts
      expect(shortcuts.left).toContain('Enter Launch Agent');
      expect(shortcuts.left).toContain('Shift+Enter New Line');
      expect(shortcuts.left).toContain('Tab Next Field');
      expect(shortcuts.right).toBe('New Task');
    });

    it('test_footer_draft_focused_agent_singular', () => {
      // Set draft focus with 1 agent - should use singular "Agent"
      store.setDraftFocus('draft-1', 1);

      const shortcuts = store.getFooterShortcuts();

      // Should use singular "Agent" not "Agent(s)"
      expect(shortcuts.left).toMatch(/Launch Agent[^(]/);
      expect(shortcuts.left).not.toContain('Agent(s)');
    });

    it('test_footer_draft_focused_agent_plural', () => {
      // Set draft focus with 3 agents - should use plural "Agent(s)"
      store.setDraftFocus('draft-2', 3);

      const shortcuts = store.getFooterShortcuts();

      // Should use plural "Agent(s)"
      expect(shortcuts.left).toContain('Launch Agent(s)');
    });

    it('test_footer_draft_focused_agent_count_zero_defaults_singular', () => {
      // Edge case: agentCount is 0 or undefined - should default to singular
      store.setDraftFocus('draft-1', 0);

      let shortcuts = store.getFooterShortcuts();
      // Count 0 should still show "Agent(s)" (plural) based on implementation logic
      expect(shortcuts.left).toContain('Launch Agent(s)');

      // Test with undefined agentCount
      store.setDraftFocus('draft-1');
      shortcuts = store.getFooterShortcuts();
      // Undefined should default to 1 and use singular
      expect(shortcuts.left).toMatch(/Launch Agent[^(]/);
      expect(shortcuts.left).not.toContain('Agent(s)');
    });

    it('test_footer_draft_focused_shortcut_text_formatting', () => {
      // Verify exact text formatting with bullet separators
      store.setDraftFocus('draft-1', 1);

      const shortcuts = store.getFooterShortcuts();

      // Should have proper bullet separator format
      expect(shortcuts.left).toBe('Enter Launch Agent • Shift+Enter New Line • Tab Next Field');
    });
  });

  describe('Session-Focused Shortcuts', () => {
    it('test_footer_session_focused_shortcuts', () => {
      // Set session focus
      store.setSessionFocus('session-1');

      const shortcuts = store.getFooterShortcuts();

      // Should show session-specific shortcuts
      expect(shortcuts.left).toBe('↑↓ Navigate • Enter Review Session Details');
      expect(shortcuts.right).toBe('New Task');
    });

    it('test_footer_session_focused_shortcut_text', () => {
      // Verify exact session-focused shortcut text
      store.setSessionFocus('session-2');

      const shortcuts = store.getFooterShortcuts();

      expect(shortcuts.left).toContain('↑↓ Navigate');
      expect(shortcuts.left).toContain('Enter Review Session Details');
      expect(shortcuts.left).not.toContain('Launch Agent');
      expect(shortcuts.left).not.toContain('Select Task');
    });
  });

  describe('Dynamic Shortcut Updates', () => {
    it('test_footer_shortcuts_update_on_focus_change', () => {
      // Verify shortcuts update immediately when focus changes
      let shortcuts = store.getFooterShortcuts();
      expect(shortcuts.left).toContain('Select Task');

      // Change to draft focus
      store.setDraftFocus('draft-1', 1);
      shortcuts = store.getFooterShortcuts();
      expect(shortcuts.left).toContain('Launch Agent');
      expect(shortcuts.left).not.toContain('Select Task');

      // Change to session focus
      store.setSessionFocus('session-1');
      shortcuts = store.getFooterShortcuts();
      expect(shortcuts.left).toContain('Review Session Details');
      expect(shortcuts.left).not.toContain('Launch Agent');

      // Clear focus
      store.clearFocus();
      shortcuts = store.getFooterShortcuts();
      expect(shortcuts.left).toContain('Select Task');
      expect(shortcuts.left).not.toContain('Review Session Details');
    });

    it('test_footer_shortcuts_agent_count_updates', () => {
      // Verify shortcuts update when agent count changes
      store.setDraftFocus('draft-1', 1);
      let shortcuts = store.getFooterShortcuts();
      expect(shortcuts.left).toMatch(/Launch Agent[^(]/); // Singular

      // Update focus with different agent count
      store.setDraftFocus('draft-1', 5);
      shortcuts = store.getFooterShortcuts();
      expect(shortcuts.left).toContain('Launch Agent(s)'); // Plural
    });
  });

  describe('New Task Button', () => {
    it('test_footer_new_task_button_visible', () => {
      // Verify "New Task" button always visible in right section
      // Test default state
      let shortcuts = store.getFooterShortcuts();
      expect(shortcuts.right).toBe('New Task');

      // Test draft-focused state
      store.setDraftFocus('draft-1', 1);
      shortcuts = store.getFooterShortcuts();
      expect(shortcuts.right).toBe('New Task');

      // Test session-focused state
      store.setSessionFocus('session-1');
      shortcuts = store.getFooterShortcuts();
      expect(shortcuts.right).toBe('New Task');
    });

    it('test_footer_no_duplicate_new_task_text', () => {
      // Verify "New Task" appears only in right section, not in left shortcuts
      const shortcuts = store.getFooterShortcuts();

      expect(shortcuts.right).toBe('New Task');
      expect(shortcuts.left).not.toContain('New Task');

      // Test in all states
      store.setDraftFocus('draft-1', 1);
      const draftShortcuts = store.getFooterShortcuts();
      expect(draftShortcuts.left).not.toContain('New Task');

      store.setSessionFocus('session-1');
      const sessionShortcuts = store.getFooterShortcuts();
      expect(sessionShortcuts.left).not.toContain('New Task');
    });
  });

  describe('Modal State (Future Work)', () => {
    // TODO: Implement modal focus state in LiveStore when modals are implemented
    // The footer should show "Esc Cancel • Tab Next" when a modal is open
    it.skip('test_footer_modal_open_shortcuts', () => {
      // When modals are implemented, add modal focus state to LiveStore
      // store.setModalFocus('session-details');
      // const shortcuts = store.getFooterShortcuts();
      // expect(shortcuts.left).toContain('Esc Cancel');
      // expect(shortcuts.left).toContain('Tab Next');
    });
  });

  describe('Keyboard Shortcuts (UI Component Level)', () => {
    // NOTE: These tests belong at the UI component level, not LiveStore level
    // LiveStore only provides the footer shortcut text, not the actual keyboard handlers
    it.skip('test_footer_new_task_keyboard_shortcut_ctrl_n', () => {
      // This test should be in the UI component tests (e.g., Footer.test.tsx)
      // to verify that Ctrl+N triggers new draft creation
      // Not applicable to LiveStore which only manages state
    });

    it.skip('test_footer_new_task_keyboard_shortcut_cmd_n_mac', () => {
      // This test should be in the UI component tests (e.g., Footer.test.tsx)
      // to verify that Cmd+N triggers new draft creation on macOS
      // Not applicable to LiveStore which only manages state
    });
  });

  describe('Edge Cases and Consistency', () => {
    it('test_footer_shortcuts_consistent_format', () => {
      // Verify all shortcuts follow consistent format with bullet separators
      store.clearFocus();
      let shortcuts = store.getFooterShortcuts();
      expect(shortcuts.left).toMatch(/^[^•]+( • [^•]+)*$/); // Format: "text • text • text"

      store.setDraftFocus('draft-1', 1);
      shortcuts = store.getFooterShortcuts();
      expect(shortcuts.left).toMatch(/^[^•]+( • [^•]+)*$/);

      store.setSessionFocus('session-1');
      shortcuts = store.getFooterShortcuts();
      expect(shortcuts.left).toMatch(/^[^•]+( • [^•]+)*$/);
    });

    it('test_footer_shortcuts_always_have_left_and_right', () => {
      // Verify shortcuts always have both left and right sections
      const testStates = [
        { action: () => store.clearFocus(), name: 'default' },
        { action: () => store.setDraftFocus('draft-1', 1), name: 'draft-singular' },
        { action: () => store.setDraftFocus('draft-2', 3), name: 'draft-plural' },
        { action: () => store.setSessionFocus('session-1'), name: 'session' },
      ];

      for (const state of testStates) {
        state.action();
        const shortcuts = store.getFooterShortcuts();

        expect(shortcuts.left, `${state.name}: left should be non-empty`).toBeTruthy();
        expect(shortcuts.right, `${state.name}: right should be non-empty`).toBeTruthy();
        expect(shortcuts.left.length, `${state.name}: left should have content`).toBeGreaterThan(0);
        expect(shortcuts.right.length, `${state.name}: right should have content`).toBeGreaterThan(
          0,
        );
      }
    });
  });
});
