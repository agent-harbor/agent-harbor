/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * M-MVVM-4: Footer Shortcuts ViewModel Tests
 *
 * Comprehensive test suite for footer shortcuts ViewModel covering:
 * - Context-sensitive shortcut changes
 * - Draft textarea context shortcuts (Enter Launch Agent(s))
 * - Session card context shortcuts (Enter Review Session Details)
 * - Modal/dialog context shortcuts (Esc Cancel)
 * - Platform detection (Mac vs Windows/Linux)
 * - Singular/plural "Agent(s)" based on count
 * - Default shortcuts when no special context
 *
 * Pure unit tests - no browser or TestClock needed.
 */

import { describe, it, expect, vi } from 'vitest';
import {
  FooterShortcutsVM,
  detectPlatform,
  getPlatformModifier,
  formatAgentText,
  formatShortcutsString,
  type FooterShortcutsConfig,
  type FooterContext,
  type Shortcut,
} from '../footer-shortcuts-vm';

/**
 * Helper to create a test configuration fixture
 */
function createTestConfig(overrides?: Partial<FooterShortcutsConfig>): FooterShortcutsConfig {
  return {
    onShortcutsChange: vi.fn(),
    platformOverride: 'linux', // Default to linux for deterministic tests
    ...overrides,
  };
}

describe('M-MVVM-4: Footer Shortcuts ViewModel Tests', () => {
  // ===========================================================================
  // Pure Helper Function Tests
  // ===========================================================================

  describe('Pure Helper Functions', () => {
    describe('detectPlatform', () => {
      it('test_detect_platform_mac: verifies Mac platform detection', () => {
        expect(detectPlatform('MacIntel')).toBe('mac');
        expect(detectPlatform('MacPPC')).toBe('mac');
        expect(detectPlatform('darwin')).toBe('mac');
        expect(detectPlatform('Mac68K')).toBe('mac');
      });

      it('test_detect_platform_windows: verifies Windows platform detection', () => {
        expect(detectPlatform('Win32')).toBe('windows');
        expect(detectPlatform('Win64')).toBe('windows');
        expect(detectPlatform('Windows')).toBe('windows');
      });

      it('test_detect_platform_linux: verifies Linux platform detection', () => {
        expect(detectPlatform('Linux')).toBe('linux');
        expect(detectPlatform('Linux x86_64')).toBe('linux');
        expect(detectPlatform('Linux armv7l')).toBe('linux');
      });

      it('test_detect_platform_fallback: verifies fallback to linux', () => {
        expect(detectPlatform(undefined)).toBe('linux');
        expect(detectPlatform('')).toBe('linux');
        expect(detectPlatform('Unknown')).toBe('linux');
        expect(detectPlatform('FreeBSD')).toBe('linux'); // Unix-like defaults to linux
      });
    });

    describe('getPlatformModifier', () => {
      it('test_get_platform_modifier_mac: verifies Cmd for Mac', () => {
        expect(getPlatformModifier('mac')).toBe('Cmd');
      });

      it('test_get_platform_modifier_windows: verifies Ctrl for Windows', () => {
        expect(getPlatformModifier('windows')).toBe('Ctrl');
      });

      it('test_get_platform_modifier_linux: verifies Ctrl for Linux', () => {
        expect(getPlatformModifier('linux')).toBe('Ctrl');
      });
    });

    describe('formatAgentText', () => {
      it('test_format_agent_text_singular: verifies singular form for count 1', () => {
        expect(formatAgentText(1)).toBe('Agent');
      });

      it('test_format_agent_text_plural: verifies plural form for count > 1', () => {
        expect(formatAgentText(2)).toBe('Agent(s)');
        expect(formatAgentText(3)).toBe('Agent(s)');
        expect(formatAgentText(10)).toBe('Agent(s)');
        expect(formatAgentText(100)).toBe('Agent(s)');
      });

      it('test_format_agent_text_zero: verifies plural form for count 0', () => {
        // Zero agents should use plural form
        expect(formatAgentText(0)).toBe('Agent(s)');
      });

      it('test_format_agent_text_negative: verifies plural form for negative count', () => {
        // Edge case: negative numbers use plural
        expect(formatAgentText(-1)).toBe('Agent(s)');
      });
    });

    describe('formatShortcutsString', () => {
      it('test_format_shortcuts_single: verifies single shortcut formatting', () => {
        const shortcuts: Shortcut[] = [{ keys: 'Enter', action: 'Submit' }];
        expect(formatShortcutsString(shortcuts)).toBe('Enter Submit');
      });

      it('test_format_shortcuts_multiple: verifies multiple shortcuts with bullet separator', () => {
        const shortcuts: Shortcut[] = [
          { keys: 'Enter', action: 'Submit' },
          { keys: 'Tab', action: 'Next' },
        ];
        expect(formatShortcutsString(shortcuts)).toBe('Enter Submit • Tab Next');
      });

      it('test_format_shortcuts_three: verifies three shortcuts formatting', () => {
        const shortcuts: Shortcut[] = [
          { keys: 'Enter', action: 'Submit' },
          { keys: 'Shift+Enter', action: 'New Line' },
          { keys: 'Tab', action: 'Next Field' },
        ];
        expect(formatShortcutsString(shortcuts)).toBe(
          'Enter Submit • Shift+Enter New Line • Tab Next Field',
        );
      });

      it('test_format_shortcuts_empty: verifies empty array returns empty string', () => {
        expect(formatShortcutsString([])).toBe('');
      });
    });
  });

  // ===========================================================================
  // ViewModel Context Tests
  // ===========================================================================

  describe('Context Management', () => {
    it('test_context_default: verifies default context on initialization', () => {
      const config = createTestConfig();
      const vm = new FooterShortcutsVM(config);

      expect(vm.context).toBe('default');
    });

    it('test_context_set_task_feed: verifies setting task-feed context', () => {
      const config = createTestConfig();
      const vm = new FooterShortcutsVM(config);

      vm.setContext('task-feed');

      expect(vm.context).toBe('task-feed');
    });

    it('test_context_set_draft_textarea: verifies setting draft-textarea context', () => {
      const config = createTestConfig();
      const vm = new FooterShortcutsVM(config);

      vm.setContext('draft-textarea');

      expect(vm.context).toBe('draft-textarea');
    });

    it('test_context_set_session_card: verifies setting session-card context', () => {
      const config = createTestConfig();
      const vm = new FooterShortcutsVM(config);

      vm.setContext('session-card');

      expect(vm.context).toBe('session-card');
    });

    it('test_context_set_modal: verifies setting modal context', () => {
      const config = createTestConfig();
      const vm = new FooterShortcutsVM(config);

      vm.setContext('modal');

      expect(vm.context).toBe('modal');
    });

    it('test_context_change_triggers_callback: verifies callback on context change', () => {
      const onShortcutsChange = vi.fn();
      const config = createTestConfig({ onShortcutsChange });
      const vm = new FooterShortcutsVM(config);

      vm.setContext('draft-textarea');

      expect(onShortcutsChange).toHaveBeenCalledTimes(1);
      expect(onShortcutsChange).toHaveBeenCalledWith(
        expect.objectContaining({
          left: expect.any(String),
          right: 'New Task',
        }),
      );
    });

    it('test_context_same_value_no_callback: verifies no callback when setting same context', () => {
      const onShortcutsChange = vi.fn();
      const config = createTestConfig({ onShortcutsChange });
      const vm = new FooterShortcutsVM(config);

      vm.setContext('default'); // Same as initial
      vm.setContext('default'); // Same again

      expect(onShortcutsChange).not.toHaveBeenCalled();
    });
  });

  // ===========================================================================
  // Context-Sensitive Shortcut Tests
  // ===========================================================================

  describe('Context-Sensitive Shortcuts', () => {
    it('test_shortcuts_default_context: verifies default context shortcuts', () => {
      const config = createTestConfig();
      const vm = new FooterShortcutsVM(config);

      const shortcuts = vm.getFooterShortcuts();

      expect(shortcuts.left).toBe('↑↓ Navigate • Enter Select Task');
      expect(shortcuts.right).toBe('New Task');
    });

    it('test_shortcuts_task_feed_context: verifies task-feed context shortcuts', () => {
      const config = createTestConfig();
      const vm = new FooterShortcutsVM(config);

      vm.setContext('task-feed');
      const shortcuts = vm.getFooterShortcuts();

      expect(shortcuts.left).toBe('↑↓ Navigate • Enter Select Task');
      expect(shortcuts.right).toBe('New Task');
    });

    it('test_shortcuts_draft_textarea_context: verifies draft-textarea context shortcuts', () => {
      const config = createTestConfig();
      const vm = new FooterShortcutsVM(config);

      vm.setContext('draft-textarea');
      const shortcuts = vm.getFooterShortcuts();

      expect(shortcuts.left).toBe('Enter Launch Agent • Shift+Enter New Line • Tab Next Field');
      expect(shortcuts.right).toBe('New Task');
    });

    it('test_shortcuts_session_card_context: verifies session-card context shortcuts', () => {
      const config = createTestConfig();
      const vm = new FooterShortcutsVM(config);

      vm.setContext('session-card');
      const shortcuts = vm.getFooterShortcuts();

      expect(shortcuts.left).toBe('↑↓ Navigate • Enter Review Session Details');
      expect(shortcuts.right).toBe('New Task');
    });

    it('test_shortcuts_modal_context: verifies modal context shortcuts', () => {
      const config = createTestConfig();
      const vm = new FooterShortcutsVM(config);

      vm.setContext('modal');
      const shortcuts = vm.getFooterShortcuts();

      expect(shortcuts.left).toBe('Esc Cancel • Tab Next • Shift+Tab Previous');
      expect(shortcuts.right).toBe('New Task');
    });
  });

  // ===========================================================================
  // Draft Textarea Shortcuts Tests
  // ===========================================================================

  describe('Draft Textarea Context', () => {
    it('test_draft_textarea_shortcuts_enter_launch: verifies Enter Launch Agent text', () => {
      const config = createTestConfig();
      const vm = new FooterShortcutsVM(config);
      vm.setContext('draft-textarea');

      const shortcuts = vm.getShortcutsForContext();

      expect(shortcuts[0]!.keys).toBe('Enter');
      expect(shortcuts[0]!.action).toContain('Launch');
    });

    it('test_draft_textarea_shortcuts_shift_enter: verifies Shift+Enter New Line', () => {
      const config = createTestConfig();
      const vm = new FooterShortcutsVM(config);
      vm.setContext('draft-textarea');

      const shortcuts = vm.getShortcutsForContext();

      expect(shortcuts[1]).toEqual({ keys: 'Shift+Enter', action: 'New Line' });
    });

    it('test_draft_textarea_shortcuts_tab: verifies Tab Next Field', () => {
      const config = createTestConfig();
      const vm = new FooterShortcutsVM(config);
      vm.setContext('draft-textarea');

      const shortcuts = vm.getShortcutsForContext();

      expect(shortcuts[2]).toEqual({ keys: 'Tab', action: 'Next Field' });
    });
  });

  // ===========================================================================
  // Session Card Shortcuts Tests
  // ===========================================================================

  describe('Session Card Context', () => {
    it('test_session_card_navigate: verifies navigation shortcut', () => {
      const config = createTestConfig();
      const vm = new FooterShortcutsVM(config);
      vm.setContext('session-card');

      const shortcuts = vm.getShortcutsForContext();

      expect(shortcuts[0]).toEqual({ keys: '↑↓', action: 'Navigate' });
    });

    it('test_session_card_review_details: verifies Enter Review Session Details', () => {
      const config = createTestConfig();
      const vm = new FooterShortcutsVM(config);
      vm.setContext('session-card');

      const shortcuts = vm.getShortcutsForContext();

      expect(shortcuts[1]).toEqual({ keys: 'Enter', action: 'Review Session Details' });
    });
  });

  // ===========================================================================
  // Modal Shortcuts Tests
  // ===========================================================================

  describe('Modal/Dialog Context', () => {
    it('test_modal_esc_cancel: verifies Esc Cancel shortcut', () => {
      const config = createTestConfig();
      const vm = new FooterShortcutsVM(config);
      vm.setContext('modal');

      const shortcuts = vm.getShortcutsForContext();

      expect(shortcuts[0]).toEqual({ keys: 'Esc', action: 'Cancel' });
    });

    it('test_modal_tab_next: verifies Tab Next shortcut', () => {
      const config = createTestConfig();
      const vm = new FooterShortcutsVM(config);
      vm.setContext('modal');

      const shortcuts = vm.getShortcutsForContext();

      expect(shortcuts[1]).toEqual({ keys: 'Tab', action: 'Next' });
    });

    it('test_modal_shift_tab_previous: verifies Shift+Tab Previous shortcut', () => {
      const config = createTestConfig();
      const vm = new FooterShortcutsVM(config);
      vm.setContext('modal');

      const shortcuts = vm.getShortcutsForContext();

      expect(shortcuts[2]).toEqual({ keys: 'Shift+Tab', action: 'Previous' });
    });
  });

  // ===========================================================================
  // Platform Detection Tests
  // ===========================================================================

  describe('Platform Detection', () => {
    it('test_platform_mac_override: verifies Mac platform override', () => {
      const config = createTestConfig({ platformOverride: 'mac' });
      const vm = new FooterShortcutsVM(config);

      expect(vm.platform).toBe('mac');
      expect(vm.platformModifier).toBe('Cmd');
    });

    it('test_platform_windows_override: verifies Windows platform override', () => {
      const config = createTestConfig({ platformOverride: 'windows' });
      const vm = new FooterShortcutsVM(config);

      expect(vm.platform).toBe('windows');
      expect(vm.platformModifier).toBe('Ctrl');
    });

    it('test_platform_linux_override: verifies Linux platform override', () => {
      const config = createTestConfig({ platformOverride: 'linux' });
      const vm = new FooterShortcutsVM(config);

      expect(vm.platform).toBe('linux');
      expect(vm.platformModifier).toBe('Ctrl');
    });

    it('test_new_task_shortcut_mac: verifies Cmd+N on Mac', () => {
      const config = createTestConfig({ platformOverride: 'mac' });
      const vm = new FooterShortcutsVM(config);

      expect(vm.newTaskShortcut).toBe('Cmd+N');
    });

    it('test_new_task_shortcut_windows: verifies Ctrl+N on Windows', () => {
      const config = createTestConfig({ platformOverride: 'windows' });
      const vm = new FooterShortcutsVM(config);

      expect(vm.newTaskShortcut).toBe('Ctrl+N');
    });

    it('test_new_task_shortcut_linux: verifies Ctrl+N on Linux', () => {
      const config = createTestConfig({ platformOverride: 'linux' });
      const vm = new FooterShortcutsVM(config);

      expect(vm.newTaskShortcut).toBe('Ctrl+N');
    });
  });

  // ===========================================================================
  // Agent Count Tests (Singular/Plural)
  // ===========================================================================

  describe('Agent Count (Singular/Plural)', () => {
    it('test_agent_count_default: verifies default agent count is 1', () => {
      const config = createTestConfig();
      const vm = new FooterShortcutsVM(config);

      expect(vm.selectedAgentCount).toBe(1);
    });

    it('test_agent_count_singular: verifies singular "Agent" for count 1', () => {
      const config = createTestConfig();
      const vm = new FooterShortcutsVM(config);
      vm.setContext('draft-textarea');
      vm.setSelectedAgentCount(1);

      const shortcuts = vm.getFooterShortcuts();

      expect(shortcuts.left).toContain('Launch Agent');
      expect(shortcuts.left).not.toContain('Agent(s)');
    });

    it('test_agent_count_plural_two: verifies plural "Agent(s)" for count 2', () => {
      const config = createTestConfig();
      const vm = new FooterShortcutsVM(config);
      vm.setContext('draft-textarea');
      vm.setSelectedAgentCount(2);

      const shortcuts = vm.getFooterShortcuts();

      expect(shortcuts.left).toContain('Launch Agent(s)');
    });

    it('test_agent_count_plural_many: verifies plural "Agent(s)" for count > 2', () => {
      const config = createTestConfig();
      const vm = new FooterShortcutsVM(config);
      vm.setContext('draft-textarea');
      vm.setSelectedAgentCount(5);

      const shortcuts = vm.getFooterShortcuts();

      expect(shortcuts.left).toContain('Launch Agent(s)');
    });

    it('test_agent_count_zero_normalized: verifies zero is normalized to 1', () => {
      const config = createTestConfig();
      const vm = new FooterShortcutsVM(config);
      vm.setContext('draft-textarea');
      vm.setSelectedAgentCount(0);

      // Zero should be normalized to 1 (minimum)
      expect(vm.selectedAgentCount).toBe(1);
      const shortcuts = vm.getFooterShortcuts();
      expect(shortcuts.left).toContain('Launch Agent');
      expect(shortcuts.left).not.toContain('Agent(s)');
    });

    it('test_agent_count_negative_normalized: verifies negative is normalized to 1', () => {
      const config = createTestConfig();
      const vm = new FooterShortcutsVM(config);
      vm.setContext('draft-textarea');
      vm.setSelectedAgentCount(-5);

      // Negative should be normalized to 1 (minimum)
      expect(vm.selectedAgentCount).toBe(1);
    });

    it('test_agent_count_callback_in_draft_context: verifies callback triggered when count changes in draft context', () => {
      const onShortcutsChange = vi.fn();
      const config = createTestConfig({ onShortcutsChange });
      const vm = new FooterShortcutsVM(config);
      vm.setContext('draft-textarea');
      onShortcutsChange.mockClear(); // Clear the context change callback

      vm.setSelectedAgentCount(3);

      expect(onShortcutsChange).toHaveBeenCalledTimes(1);
    });

    it('test_agent_count_no_callback_outside_draft: verifies no callback when count changes outside draft context', () => {
      const onShortcutsChange = vi.fn();
      const config = createTestConfig({ onShortcutsChange });
      const vm = new FooterShortcutsVM(config);
      // In default context, not draft-textarea
      onShortcutsChange.mockClear();

      vm.setSelectedAgentCount(3);

      expect(onShortcutsChange).not.toHaveBeenCalled();
    });

    it('test_agent_count_same_value_no_callback: verifies no callback when setting same count', () => {
      const onShortcutsChange = vi.fn();
      const config = createTestConfig({ onShortcutsChange });
      const vm = new FooterShortcutsVM(config);
      vm.setContext('draft-textarea');
      onShortcutsChange.mockClear();

      vm.setSelectedAgentCount(1); // Same as default

      expect(onShortcutsChange).not.toHaveBeenCalled();
    });
  });

  // ===========================================================================
  // Dynamic Shortcut Updates Tests
  // ===========================================================================

  describe('Dynamic Shortcut Updates', () => {
    it('test_shortcuts_update_on_context_change: verifies shortcuts update on context change', () => {
      const config = createTestConfig();
      const vm = new FooterShortcutsVM(config);

      // Start in default
      let shortcuts = vm.getFooterShortcuts();
      expect(shortcuts.left).toContain('Select Task');

      // Change to draft-textarea
      vm.setContext('draft-textarea');
      shortcuts = vm.getFooterShortcuts();
      expect(shortcuts.left).toContain('Launch Agent');
      expect(shortcuts.left).not.toContain('Select Task');

      // Change to session-card
      vm.setContext('session-card');
      shortcuts = vm.getFooterShortcuts();
      expect(shortcuts.left).toContain('Review Session Details');
      expect(shortcuts.left).not.toContain('Launch Agent');

      // Change to modal
      vm.setContext('modal');
      shortcuts = vm.getFooterShortcuts();
      expect(shortcuts.left).toContain('Esc Cancel');
      expect(shortcuts.left).not.toContain('Review Session Details');

      // Back to default
      vm.setContext('default');
      shortcuts = vm.getFooterShortcuts();
      expect(shortcuts.left).toContain('Select Task');
    });

    it('test_shortcuts_update_on_agent_count_change: verifies shortcuts update on agent count change', () => {
      const config = createTestConfig();
      const vm = new FooterShortcutsVM(config);
      vm.setContext('draft-textarea');

      // Start with 1 agent (singular)
      vm.setSelectedAgentCount(1);
      let shortcuts = vm.getFooterShortcuts();
      expect(shortcuts.left).toMatch(/Launch Agent[^(]/);

      // Change to 3 agents (plural)
      vm.setSelectedAgentCount(3);
      shortcuts = vm.getFooterShortcuts();
      expect(shortcuts.left).toContain('Launch Agent(s)');

      // Back to 1 agent
      vm.setSelectedAgentCount(1);
      shortcuts = vm.getFooterShortcuts();
      expect(shortcuts.left).toMatch(/Launch Agent[^(]/);
    });
  });

  // ===========================================================================
  // New Task Button Tests
  // ===========================================================================

  describe('New Task Button', () => {
    it('test_new_task_always_visible: verifies New Task always in right section', () => {
      const config = createTestConfig();
      const vm = new FooterShortcutsVM(config);

      const contexts: FooterContext[] = [
        'default',
        'task-feed',
        'draft-textarea',
        'session-card',
        'modal',
      ];

      for (const context of contexts) {
        vm.setContext(context);
        const shortcuts = vm.getFooterShortcuts();
        expect(shortcuts.right).toBe('New Task');
      }
    });

    it('test_new_task_not_in_left: verifies New Task not duplicated in left section', () => {
      const config = createTestConfig();
      const vm = new FooterShortcutsVM(config);

      const contexts: FooterContext[] = [
        'default',
        'task-feed',
        'draft-textarea',
        'session-card',
        'modal',
      ];

      for (const context of contexts) {
        vm.setContext(context);
        const shortcuts = vm.getFooterShortcuts();
        expect(shortcuts.left).not.toContain('New Task');
      }
    });
  });

  // ===========================================================================
  // Computed Properties Tests
  // ===========================================================================

  describe('Computed Properties', () => {
    it('test_left_shortcuts_property: verifies leftShortcuts getter', () => {
      const config = createTestConfig();
      const vm = new FooterShortcutsVM(config);

      expect(vm.leftShortcuts).toBe('↑↓ Navigate • Enter Select Task');

      vm.setContext('modal');
      expect(vm.leftShortcuts).toBe('Esc Cancel • Tab Next • Shift+Tab Previous');
    });

    it('test_right_action_property: verifies rightAction getter', () => {
      const config = createTestConfig();
      const vm = new FooterShortcutsVM(config);

      expect(vm.rightAction).toBe('New Task');
    });

    it('test_has_navigation_shortcuts: verifies hasNavigationShortcuts computed property', () => {
      const config = createTestConfig();
      const vm = new FooterShortcutsVM(config);

      // Contexts with navigation
      expect(vm.hasNavigationShortcuts).toBe(true); // default

      vm.setContext('task-feed');
      expect(vm.hasNavigationShortcuts).toBe(true);

      vm.setContext('session-card');
      expect(vm.hasNavigationShortcuts).toBe(true);

      // Contexts without navigation
      vm.setContext('draft-textarea');
      expect(vm.hasNavigationShortcuts).toBe(false);

      vm.setContext('modal');
      expect(vm.hasNavigationShortcuts).toBe(false);
    });

    it('test_has_submit_shortcuts: verifies hasSubmitShortcuts computed property', () => {
      const config = createTestConfig();
      const vm = new FooterShortcutsVM(config);

      // Only draft-textarea has submit shortcuts
      vm.setContext('draft-textarea');
      expect(vm.hasSubmitShortcuts).toBe(true);

      vm.setContext('default');
      expect(vm.hasSubmitShortcuts).toBe(false);

      vm.setContext('modal');
      expect(vm.hasSubmitShortcuts).toBe(false);
    });

    it('test_is_modal_context: verifies isModalContext computed property', () => {
      const config = createTestConfig();
      const vm = new FooterShortcutsVM(config);

      vm.setContext('modal');
      expect(vm.isModalContext).toBe(true);

      vm.setContext('default');
      expect(vm.isModalContext).toBe(false);

      vm.setContext('draft-textarea');
      expect(vm.isModalContext).toBe(false);
    });
  });

  // ===========================================================================
  // getShortcutsForContextType Tests
  // ===========================================================================

  describe('getShortcutsForContextType', () => {
    it('test_get_shortcuts_for_specific_context: verifies getting shortcuts for any context', () => {
      const config = createTestConfig();
      const vm = new FooterShortcutsVM(config);

      // Can get shortcuts for any context without changing current context
      const modalShortcuts = vm.getShortcutsForContextType('modal');
      expect(modalShortcuts[0]!.keys).toBe('Esc');

      // Current context should still be default
      expect(vm.context).toBe('default');
    });
  });

  // ===========================================================================
  // Edge Cases and Consistency Tests
  // ===========================================================================

  describe('Edge Cases and Consistency', () => {
    it('test_shortcuts_consistent_format: verifies all shortcuts follow bullet separator format', () => {
      const config = createTestConfig();
      const vm = new FooterShortcutsVM(config);

      const contexts: FooterContext[] = [
        'default',
        'task-feed',
        'draft-textarea',
        'session-card',
        'modal',
      ];

      for (const context of contexts) {
        vm.setContext(context);
        const shortcuts = vm.getFooterShortcuts();
        // Format should be "text • text • text" with bullet separators
        expect(shortcuts.left).toMatch(/^[^•]+( • [^•]+)*$/);
      }
    });

    it('test_shortcuts_always_have_both_sections: verifies left and right always populated', () => {
      const config = createTestConfig();
      const vm = new FooterShortcutsVM(config);

      const contexts: FooterContext[] = [
        'default',
        'task-feed',
        'draft-textarea',
        'session-card',
        'modal',
      ];

      for (const context of contexts) {
        vm.setContext(context);
        const shortcuts = vm.getFooterShortcuts();

        expect(shortcuts.left.length, `${context}: left should have content`).toBeGreaterThan(0);
        expect(shortcuts.right.length, `${context}: right should have content`).toBeGreaterThan(0);
      }
    });

    it('test_vm_without_config: verifies VM works without any config', () => {
      const vm = new FooterShortcutsVM();

      expect(vm.context).toBe('default');
      expect(vm.selectedAgentCount).toBe(1);
      expect(vm.getFooterShortcuts()).toEqual({
        left: '↑↓ Navigate • Enter Select Task',
        right: 'New Task',
      });
    });

    it('test_vm_without_callback: verifies VM works without callback', () => {
      const vm = new FooterShortcutsVM({ platformOverride: 'linux' });

      // Should not throw when changing context without callback
      vm.setContext('draft-textarea');
      vm.setSelectedAgentCount(5);

      expect(vm.context).toBe('draft-textarea');
      expect(vm.selectedAgentCount).toBe(5);
    });
  });

  // ===========================================================================
  // Integration with Existing Footer Shortcuts
  // ===========================================================================

  describe('Integration with LiveStore Footer Shortcuts', () => {
    // These tests verify compatibility with the existing LiveStore.getFooterShortcuts() format

    it('test_format_matches_live_store_default: verifies format matches LiveStore default', () => {
      const config = createTestConfig();
      const vm = new FooterShortcutsVM(config);

      const shortcuts = vm.getFooterShortcuts();

      // Should match LiveStore's default format exactly
      expect(shortcuts.left).toBe('↑↓ Navigate • Enter Select Task');
      expect(shortcuts.right).toBe('New Task');
    });

    it('test_format_matches_live_store_draft_singular: verifies format matches LiveStore draft singular', () => {
      const config = createTestConfig();
      const vm = new FooterShortcutsVM(config);
      vm.setContext('draft-textarea');
      vm.setSelectedAgentCount(1);

      const shortcuts = vm.getFooterShortcuts();

      // Should match LiveStore's draft format with singular Agent
      expect(shortcuts.left).toBe('Enter Launch Agent • Shift+Enter New Line • Tab Next Field');
      expect(shortcuts.right).toBe('New Task');
    });

    it('test_format_matches_live_store_draft_plural: verifies format matches LiveStore draft plural', () => {
      const config = createTestConfig();
      const vm = new FooterShortcutsVM(config);
      vm.setContext('draft-textarea');
      vm.setSelectedAgentCount(3);

      const shortcuts = vm.getFooterShortcuts();

      // Should match LiveStore's draft format with plural Agent(s)
      expect(shortcuts.left).toBe('Enter Launch Agent(s) • Shift+Enter New Line • Tab Next Field');
      expect(shortcuts.right).toBe('New Task');
    });

    it('test_format_matches_live_store_session: verifies format matches LiveStore session format', () => {
      const config = createTestConfig();
      const vm = new FooterShortcutsVM(config);
      vm.setContext('session-card');

      const shortcuts = vm.getFooterShortcuts();

      // Should match LiveStore's session card format
      expect(shortcuts.left).toBe('↑↓ Navigate • Enter Review Session Details');
      expect(shortcuts.right).toBe('New Task');
    });
  });
});
