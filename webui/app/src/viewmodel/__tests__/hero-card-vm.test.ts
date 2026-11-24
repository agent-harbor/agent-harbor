/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Hero Card ViewModel Tests
 *
 * Comprehensive test suite for the hero card ViewModel covering:
 * - Card assignment and type tracking
 * - Docking state transitions
 * - Elapsed time formatting (mm:ss while active)
 * - Time freeze on completion
 * - Stop button visibility based on card type
 * - Transition from hero to regular card on completion
 * - Tick updates for elapsed time
 * - Edge cases (no card, rapid transitions)
 * - Callbacks
 *
 * **Architecture Note**: ViewModels expose state as ENUMS, not display values.
 * Display mapping (colors, CSS classes, icons) is handled by the View layer.
 * These tests only verify semantic state.
 *
 * Pure unit tests -- no browser, DOM, or SolidJS needed.
 */

import { describe, it, expect, vi } from 'vitest';
import {
  HeroCardVM,
  type HeroCardConfig,
  // Helper functions
  formatElapsedTime,
  canStopCardType,
  calculateElapsedMs,
} from '@agent-harbor/webui-shared/viewmodel/hero-card-vm';
import type { ActivityCardType } from '@agent-harbor/webui-shared/viewmodel/activity-card-vm';

// =============================================================================
// Test Fixtures
// =============================================================================

/**
 * Creates a basic hero card config with optional overrides.
 */
function createConfig(overrides?: Partial<HeroCardConfig>): HeroCardConfig {
  return {
    onStop: vi.fn(),
    onComplete: vi.fn(),
    onDockChange: vi.fn(),
    onCardChange: vi.fn(),
    ...overrides,
  };
}

// =============================================================================
// Tests
// =============================================================================

describe('Hero Card ViewModel Tests', () => {
  // ===========================================================================
  // Pure Helper Function Tests
  // ===========================================================================

  describe('formatElapsedTime', () => {
    it('test_format_zero: formats 0ms as 00:00', () => {
      expect(formatElapsedTime(0)).toBe('00:00');
    });

    it('test_format_one_second: formats 1000ms as 00:01', () => {
      expect(formatElapsedTime(1000)).toBe('00:01');
    });

    it('test_format_ten_seconds: formats 10000ms as 00:10', () => {
      expect(formatElapsedTime(10000)).toBe('00:10');
    });

    it('test_format_one_minute: formats 60000ms as 01:00', () => {
      expect(formatElapsedTime(60000)).toBe('01:00');
    });

    it('test_format_one_minute_thirty: formats 90000ms as 01:30', () => {
      expect(formatElapsedTime(90000)).toBe('01:30');
    });

    it('test_format_five_minutes: formats 300000ms as 05:00', () => {
      expect(formatElapsedTime(300000)).toBe('05:00');
    });

    it('test_format_ten_minutes_forty_five: formats 645000ms as 10:45', () => {
      expect(formatElapsedTime(645000)).toBe('10:45');
    });

    it('test_format_thirty_minutes: formats 1800000ms as 30:00', () => {
      expect(formatElapsedTime(1800000)).toBe('30:00');
    });

    it('test_format_fifty_nine_minutes_fifty_nine: formats 3599000ms as 59:59', () => {
      expect(formatElapsedTime(3599000)).toBe('59:59');
    });

    it('test_format_one_hour: formats 3600000ms as 60:00', () => {
      expect(formatElapsedTime(3600000)).toBe('60:00');
    });

    it('test_format_ninety_minutes: formats 5400000ms as 90:00', () => {
      expect(formatElapsedTime(5400000)).toBe('90:00');
    });

    it('test_format_negative: treats negative values as 0', () => {
      expect(formatElapsedTime(-1000)).toBe('00:00');
      expect(formatElapsedTime(-60000)).toBe('00:00');
    });

    it('test_format_sub_second: sub-second values show 00:00', () => {
      expect(formatElapsedTime(500)).toBe('00:00');
      expect(formatElapsedTime(999)).toBe('00:00');
    });

    it('test_format_partial_second: partial seconds are floored', () => {
      expect(formatElapsedTime(1500)).toBe('00:01');
      expect(formatElapsedTime(1999)).toBe('00:01');
      expect(formatElapsedTime(2000)).toBe('00:02');
    });

    it('test_format_leading_zeros: always shows leading zeros', () => {
      expect(formatElapsedTime(5000)).toBe('00:05');
      expect(formatElapsedTime(65000)).toBe('01:05');
      expect(formatElapsedTime(125000)).toBe('02:05');
    });

    it('test_format_large_values: handles very large values', () => {
      // 999 minutes = 999:00
      expect(formatElapsedTime(59940000)).toBe('999:00');
      // Over 1000 minutes still works
      expect(formatElapsedTime(60060000)).toBe('1001:00');
    });
  });

  describe('canStopCardType', () => {
    it('test_can_stop_ran: ran cards can be stopped', () => {
      expect(canStopCardType('ran')).toBe(true);
    });

    it('test_cannot_stop_thought: thought cards cannot be stopped', () => {
      expect(canStopCardType('thought')).toBe(false);
    });

    it('test_cannot_stop_edited: edited cards cannot be stopped', () => {
      expect(canStopCardType('edited')).toBe(false);
    });

    it('test_cannot_stop_read: read cards cannot be stopped', () => {
      expect(canStopCardType('read')).toBe(false);
    });

    it('test_cannot_stop_deleted: deleted cards cannot be stopped', () => {
      expect(canStopCardType('deleted')).toBe(false);
    });

    it('test_cannot_stop_completed: completed cards cannot be stopped', () => {
      expect(canStopCardType('completed')).toBe(false);
    });

    it('test_cannot_stop_user: user cards cannot be stopped', () => {
      expect(canStopCardType('user')).toBe(false);
    });

    it('test_cannot_stop_null: null cannot be stopped', () => {
      expect(canStopCardType(null)).toBe(false);
    });
  });

  describe('calculateElapsedMs', () => {
    it('test_calculate_elapsed_zero: same start and now returns 0', () => {
      const now = Date.now();
      expect(calculateElapsedMs(now, now)).toBe(0);
    });

    it('test_calculate_elapsed_positive: calculates positive difference', () => {
      expect(calculateElapsedMs(1000, 2000)).toBe(1000);
      expect(calculateElapsedMs(0, 5000)).toBe(5000);
    });

    it('test_calculate_elapsed_large: handles large differences', () => {
      expect(calculateElapsedMs(0, 3600000)).toBe(3600000);
    });

    it('test_calculate_elapsed_negative: clamps negative to zero', () => {
      expect(calculateElapsedMs(2000, 1000)).toBe(0);
    });
  });

  // ===========================================================================
  // Basic Instantiation Tests
  // ===========================================================================

  describe('Instantiation', () => {
    it('test_create_default: creates with default config', () => {
      const vm = new HeroCardVM();

      expect(vm.cardId).toBeNull();
      expect(vm.cardType).toBeNull();
      expect(vm.state).toBe('idle');
      expect(vm.isDocked).toBe(false);
      expect(vm.elapsedMs).toBe(0);
      expect(vm.displayTime).toBe('00:00');
    });

    it('test_create_with_config: creates with provided config', () => {
      const config = createConfig();
      const vm = new HeroCardVM(config);

      expect(vm.cardId).toBeNull();
      expect(vm.state).toBe('idle');
    });

    it('test_initial_state_accessors: initial accessors return correct values', () => {
      const vm = new HeroCardVM();

      expect(vm.hasCard).toBe(false);
      expect(vm.isActive).toBe(false);
      expect(vm.isCompleted).toBe(false);
      expect(vm.isIdle).toBe(true);
      expect(vm.canStop).toBe(false);
      expect(vm.startTimestamp).toBeNull();
    });
  });

  // ===========================================================================
  // Card Assignment Tests
  // ===========================================================================

  describe('Card Assignment', () => {
    it('test_set_card_ran: sets a ran card correctly', () => {
      const vm = new HeroCardVM();
      const startTime = Date.now();

      vm.setCard('card-1', 'ran', startTime);

      expect(vm.cardId).toBe('card-1');
      expect(vm.cardType).toBe('ran');
      expect(vm.state).toBe('active');
      expect(vm.hasCard).toBe(true);
      expect(vm.isActive).toBe(true);
      expect(vm.startTimestamp).toBe(startTime);
    });

    it('test_set_card_thought: sets a thought card correctly', () => {
      const vm = new HeroCardVM();

      vm.setCard('card-2', 'thought');

      expect(vm.cardId).toBe('card-2');
      expect(vm.cardType).toBe('thought');
      expect(vm.state).toBe('active');
    });

    it('test_set_card_edited: sets an edited card correctly', () => {
      const vm = new HeroCardVM();

      vm.setCard('card-3', 'edited');

      expect(vm.cardId).toBe('card-3');
      expect(vm.cardType).toBe('edited');
    });

    it('test_set_card_read: sets a read card correctly', () => {
      const vm = new HeroCardVM();

      vm.setCard('card-4', 'read');

      expect(vm.cardId).toBe('card-4');
      expect(vm.cardType).toBe('read');
    });

    it('test_set_card_deleted: sets a deleted card correctly', () => {
      const vm = new HeroCardVM();

      vm.setCard('card-5', 'deleted');

      expect(vm.cardId).toBe('card-5');
      expect(vm.cardType).toBe('deleted');
    });

    it('test_set_card_completed: sets a completed card correctly', () => {
      const vm = new HeroCardVM();

      vm.setCard('card-6', 'completed');

      expect(vm.cardId).toBe('card-6');
      expect(vm.cardType).toBe('completed');
    });

    it('test_set_card_user: sets a user card correctly', () => {
      const vm = new HeroCardVM();

      vm.setCard('card-7', 'user');

      expect(vm.cardId).toBe('card-7');
      expect(vm.cardType).toBe('user');
    });

    it('test_set_card_resets_elapsed: setting card resets elapsed time', () => {
      const vm = new HeroCardVM();

      // Set first card and tick
      vm.setCard('card-1', 'ran', Date.now() - 5000);
      vm.tick();

      // Elapsed should be around 5 seconds
      expect(vm.elapsedMs).toBeGreaterThan(4000);

      // Set new card
      vm.setCard('card-2', 'ran');

      // Elapsed should reset
      expect(vm.elapsedMs).toBe(0);
    });

    it('test_set_card_resets_frozen_time: setting card resets frozen time', () => {
      const vm = new HeroCardVM();

      // Set, tick, and complete
      vm.setCard('card-1', 'ran', Date.now() - 5000);
      vm.tick();
      vm.complete();

      // Time should be frozen
      const frozenTime = vm.elapsedMs;
      expect(frozenTime).toBeGreaterThan(0);

      // Set new card
      vm.setCard('card-2', 'ran');

      // Should be active again with reset time
      expect(vm.state).toBe('active');
      expect(vm.elapsedMs).toBe(0);
    });

    it('test_set_card_default_timestamp: uses current time if not provided', () => {
      const vm = new HeroCardVM();
      const before = Date.now();

      vm.setCard('card-1', 'ran');

      const after = Date.now();
      expect(vm.startTimestamp).toBeGreaterThanOrEqual(before);
      expect(vm.startTimestamp).toBeLessThanOrEqual(after);
    });

    it('test_set_card_callback: triggers onCardChange callback', () => {
      const config = createConfig();
      const vm = new HeroCardVM(config);

      vm.setCard('card-1', 'ran');

      expect(config.onCardChange).toHaveBeenCalledWith('card-1', 'ran');
    });

    it('test_set_card_replaces_previous: replaces previous card', () => {
      const config = createConfig();
      const vm = new HeroCardVM(config);

      vm.setCard('card-1', 'ran');
      expect(vm.cardId).toBe('card-1');

      vm.setCard('card-2', 'thought');
      expect(vm.cardId).toBe('card-2');
      expect(vm.cardType).toBe('thought');

      expect(config.onCardChange).toHaveBeenCalledTimes(2);
    });
  });

  // ===========================================================================
  // Clear Card Tests
  // ===========================================================================

  describe('Clear Card', () => {
    it('test_clear_card_resets_state: clears all state', () => {
      const vm = new HeroCardVM();

      vm.setCard('card-1', 'ran');
      vm.tick();
      vm.dock();

      vm.clearCard();

      expect(vm.cardId).toBeNull();
      expect(vm.cardType).toBeNull();
      expect(vm.state).toBe('idle');
      expect(vm.isDocked).toBe(false);
      expect(vm.elapsedMs).toBe(0);
      expect(vm.startTimestamp).toBeNull();
    });

    it('test_clear_card_callback: triggers onCardChange callback', () => {
      const config = createConfig();
      const vm = new HeroCardVM(config);

      vm.setCard('card-1', 'ran');
      vi.clearAllMocks();

      vm.clearCard();

      expect(config.onCardChange).toHaveBeenCalledWith(null, null);
    });

    it('test_clear_card_no_callback_if_empty: no callback if already empty', () => {
      const config = createConfig();
      const vm = new HeroCardVM(config);

      vm.clearCard();

      expect(config.onCardChange).not.toHaveBeenCalled();
    });

    it('test_clear_completed_card: clears completed card', () => {
      const vm = new HeroCardVM();

      vm.setCard('card-1', 'ran', Date.now() - 5000);
      vm.tick();
      vm.complete();

      expect(vm.state).toBe('completed');

      vm.clearCard();

      expect(vm.state).toBe('idle');
    });
  });

  // ===========================================================================
  // Docking State Tests
  // ===========================================================================

  describe('Docking State', () => {
    it('test_initial_not_docked: card is not docked initially', () => {
      const vm = new HeroCardVM();
      vm.setCard('card-1', 'ran');

      expect(vm.isDocked).toBe(false);
    });

    it('test_dock: docks the card', () => {
      const vm = new HeroCardVM();
      vm.setCard('card-1', 'ran');

      vm.dock();

      expect(vm.isDocked).toBe(true);
    });

    it('test_undock: undocks the card', () => {
      const vm = new HeroCardVM();
      vm.setCard('card-1', 'ran');
      vm.dock();

      vm.undock();

      expect(vm.isDocked).toBe(false);
    });

    it('test_dock_idempotent: docking when docked is no-op', () => {
      const config = createConfig();
      const vm = new HeroCardVM(config);
      vm.setCard('card-1', 'ran');

      vm.dock();
      vi.clearAllMocks();

      vm.dock();

      expect(vm.isDocked).toBe(true);
      expect(config.onDockChange).not.toHaveBeenCalled();
    });

    it('test_undock_idempotent: undocking when undocked is no-op', () => {
      const config = createConfig();
      const vm = new HeroCardVM(config);
      vm.setCard('card-1', 'ran');

      vm.undock();

      expect(vm.isDocked).toBe(false);
      expect(config.onDockChange).not.toHaveBeenCalled();
    });

    it('test_dock_callback: triggers onDockChange callback', () => {
      const config = createConfig();
      const vm = new HeroCardVM(config);
      vm.setCard('card-1', 'ran');

      vm.dock();

      expect(config.onDockChange).toHaveBeenCalledWith(true);
    });

    it('test_undock_callback: triggers onDockChange callback', () => {
      const config = createConfig();
      const vm = new HeroCardVM(config);
      vm.setCard('card-1', 'ran');
      vm.dock();
      vi.clearAllMocks();

      vm.undock();

      expect(config.onDockChange).toHaveBeenCalledWith(false);
    });

    it('test_set_docked_true: setDocked(true) docks', () => {
      const vm = new HeroCardVM();
      vm.setCard('card-1', 'ran');

      vm.setDocked(true);

      expect(vm.isDocked).toBe(true);
    });

    it('test_set_docked_false: setDocked(false) undocks', () => {
      const vm = new HeroCardVM();
      vm.setCard('card-1', 'ran');
      vm.dock();

      vm.setDocked(false);

      expect(vm.isDocked).toBe(false);
    });

    it('test_dock_toggle: can toggle docking state', () => {
      const vm = new HeroCardVM();
      vm.setCard('card-1', 'ran');

      vm.dock();
      expect(vm.isDocked).toBe(true);

      vm.undock();
      expect(vm.isDocked).toBe(false);

      vm.dock();
      expect(vm.isDocked).toBe(true);
    });
  });

  // ===========================================================================
  // Elapsed Time Tests
  // ===========================================================================

  describe('Elapsed Time', () => {
    it('test_initial_elapsed_zero: elapsed is 0 initially', () => {
      const vm = new HeroCardVM();

      expect(vm.elapsedMs).toBe(0);
      expect(vm.displayTime).toBe('00:00');
    });

    it('test_tick_updates_elapsed: tick updates elapsed time', () => {
      const vm = new HeroCardVM();
      const startTime = Date.now() - 5000; // 5 seconds ago

      vm.setCard('card-1', 'ran', startTime);
      vm.tick();

      expect(vm.elapsedMs).toBeGreaterThanOrEqual(4900);
      expect(vm.elapsedMs).toBeLessThanOrEqual(5200);
    });

    it('test_tick_with_explicit_now: tick uses provided now value', () => {
      const vm = new HeroCardVM();
      const startTime = 1000;

      vm.setCard('card-1', 'ran', startTime);
      vm.tick(6000);

      expect(vm.elapsedMs).toBe(5000);
    });

    it('test_multiple_ticks: multiple ticks update correctly', () => {
      const vm = new HeroCardVM();
      const startTime = 0;

      vm.setCard('card-1', 'ran', startTime);

      vm.tick(1000);
      expect(vm.elapsedMs).toBe(1000);

      vm.tick(2000);
      expect(vm.elapsedMs).toBe(2000);

      vm.tick(5000);
      expect(vm.elapsedMs).toBe(5000);
    });

    it('test_tick_no_effect_when_idle: tick has no effect when idle', () => {
      const vm = new HeroCardVM();

      vm.tick();

      expect(vm.elapsedMs).toBe(0);
    });

    it('test_tick_no_effect_when_completed: tick has no effect when completed', () => {
      const vm = new HeroCardVM();
      const startTime = 0;

      vm.setCard('card-1', 'ran', startTime);
      vm.tick(5000);
      vm.complete();

      const frozenTime = vm.elapsedMs;

      vm.tick(10000);

      expect(vm.elapsedMs).toBe(frozenTime);
    });

    it('test_set_elapsed_ms: manually sets elapsed time', () => {
      const vm = new HeroCardVM();
      vm.setCard('card-1', 'ran');

      vm.setElapsedMs(12345);

      expect(vm.elapsedMs).toBe(12345);
    });

    it('test_set_elapsed_ms_clamps_negative: clamps negative values', () => {
      const vm = new HeroCardVM();
      vm.setCard('card-1', 'ran');

      vm.setElapsedMs(-1000);

      expect(vm.elapsedMs).toBe(0);
    });

    it('test_set_elapsed_ms_no_effect_completed: no effect when completed', () => {
      const vm = new HeroCardVM();
      vm.setCard('card-1', 'ran', 0);
      vm.tick(5000);
      vm.complete();

      const frozenTime = vm.elapsedMs;

      vm.setElapsedMs(10000);

      expect(vm.elapsedMs).toBe(frozenTime);
    });

    it('test_display_time_format: display time is formatted correctly', () => {
      const vm = new HeroCardVM();
      vm.setCard('card-1', 'ran', 0);

      vm.tick(0);
      expect(vm.displayTime).toBe('00:00');

      vm.tick(5000);
      expect(vm.displayTime).toBe('00:05');

      vm.tick(65000);
      expect(vm.displayTime).toBe('01:05');

      vm.tick(3599000);
      expect(vm.displayTime).toBe('59:59');
    });

    it('test_elapsed_seconds: elapsedSeconds is calculated correctly', () => {
      const vm = new HeroCardVM();
      vm.setCard('card-1', 'ran', 0);

      vm.tick(5500);
      expect(vm.elapsedSeconds).toBe(5);

      vm.tick(65000);
      expect(vm.elapsedSeconds).toBe(65);
    });

    it('test_elapsed_minutes: elapsedMinutes is calculated correctly', () => {
      const vm = new HeroCardVM();
      vm.setCard('card-1', 'ran', 0);

      vm.tick(120000); // 2 minutes
      expect(vm.elapsedMinutes).toBe(2);

      vm.tick(150000); // 2.5 minutes
      expect(vm.elapsedMinutes).toBe(2);
    });
  });

  // ===========================================================================
  // Time Freeze Tests
  // ===========================================================================

  describe('Time Freeze on Completion', () => {
    it('test_complete_freezes_time: completion freezes elapsed time', () => {
      const vm = new HeroCardVM();
      vm.setCard('card-1', 'ran', 0);
      vm.tick(5000);

      vm.complete();

      expect(vm.elapsedMs).toBe(5000);
      expect(vm.state).toBe('completed');
    });

    it('test_complete_with_explicit_time: completion with explicit time', () => {
      const vm = new HeroCardVM();
      vm.setCard('card-1', 'ran', 0);
      vm.tick(5000);

      vm.complete(7500);

      expect(vm.elapsedMs).toBe(7500);
    });

    it('test_frozen_time_survives_tick: tick does not change frozen time', () => {
      const vm = new HeroCardVM();
      vm.setCard('card-1', 'ran', 0);
      vm.tick(5000);
      vm.complete();

      vm.tick(10000);
      vm.tick(15000);
      vm.tick(20000);

      expect(vm.elapsedMs).toBe(5000);
    });

    it('test_display_time_frozen: display time is frozen', () => {
      const vm = new HeroCardVM();
      vm.setCard('card-1', 'ran', 0);
      vm.tick(65000); // 01:05
      vm.complete();

      expect(vm.displayTime).toBe('01:05');

      vm.tick(120000);
      expect(vm.displayTime).toBe('01:05');
    });

    it('test_complete_callback: triggers onComplete callback', () => {
      const config = createConfig();
      const vm = new HeroCardVM(config);
      vm.setCard('card-1', 'ran', 0);
      vm.tick(5000);

      vm.complete();

      expect(config.onComplete).toHaveBeenCalledWith('card-1', 5000);
    });

    it('test_complete_callback_explicit_time: callback receives explicit time', () => {
      const config = createConfig();
      const vm = new HeroCardVM(config);
      vm.setCard('card-1', 'ran', 0);
      vm.tick(5000);

      vm.complete(7500);

      expect(config.onComplete).toHaveBeenCalledWith('card-1', 7500);
    });

    it('test_complete_no_effect_when_idle: complete has no effect when idle', () => {
      const config = createConfig();
      const vm = new HeroCardVM(config);

      vm.complete();

      expect(vm.state).toBe('idle');
      expect(config.onComplete).not.toHaveBeenCalled();
    });

    it('test_complete_no_effect_when_completed: complete has no effect when already completed', () => {
      const config = createConfig();
      const vm = new HeroCardVM(config);
      vm.setCard('card-1', 'ran', 0);
      vm.tick(5000);
      vm.complete();
      vi.clearAllMocks();

      vm.complete(10000);

      expect(vm.elapsedMs).toBe(5000); // Still frozen at original
      expect(config.onComplete).not.toHaveBeenCalled();
    });
  });

  // ===========================================================================
  // Stop Button Tests
  // ===========================================================================

  describe('Stop Button Visibility', () => {
    it('test_can_stop_ran_active: can stop active ran card', () => {
      const vm = new HeroCardVM();
      vm.setCard('card-1', 'ran');

      expect(vm.canStop).toBe(true);
    });

    it('test_cannot_stop_thought: cannot stop thought card', () => {
      const vm = new HeroCardVM();
      vm.setCard('card-1', 'thought');

      expect(vm.canStop).toBe(false);
    });

    it('test_cannot_stop_edited: cannot stop edited card', () => {
      const vm = new HeroCardVM();
      vm.setCard('card-1', 'edited');

      expect(vm.canStop).toBe(false);
    });

    it('test_cannot_stop_read: cannot stop read card', () => {
      const vm = new HeroCardVM();
      vm.setCard('card-1', 'read');

      expect(vm.canStop).toBe(false);
    });

    it('test_cannot_stop_deleted: cannot stop deleted card', () => {
      const vm = new HeroCardVM();
      vm.setCard('card-1', 'deleted');

      expect(vm.canStop).toBe(false);
    });

    it('test_cannot_stop_completed_type: cannot stop completed type card', () => {
      const vm = new HeroCardVM();
      vm.setCard('card-1', 'completed');

      expect(vm.canStop).toBe(false);
    });

    it('test_cannot_stop_user: cannot stop user card', () => {
      const vm = new HeroCardVM();
      vm.setCard('card-1', 'user');

      expect(vm.canStop).toBe(false);
    });

    it('test_cannot_stop_when_idle: cannot stop when idle', () => {
      const vm = new HeroCardVM();

      expect(vm.canStop).toBe(false);
    });

    it('test_cannot_stop_when_completed: cannot stop when completed', () => {
      const vm = new HeroCardVM();
      vm.setCard('card-1', 'ran');
      vm.complete();

      expect(vm.canStop).toBe(false);
    });

    it('test_stop_callback: stop triggers onStop callback', () => {
      const config = createConfig();
      const vm = new HeroCardVM(config);
      vm.setCard('card-1', 'ran');

      vm.stop();

      expect(config.onStop).toHaveBeenCalledWith('card-1');
    });

    it('test_stop_no_effect_non_stoppable: stop does nothing for non-stoppable types', () => {
      const config = createConfig();
      const vm = new HeroCardVM(config);
      vm.setCard('card-1', 'thought');

      vm.stop();

      expect(config.onStop).not.toHaveBeenCalled();
    });

    it('test_stop_no_effect_when_completed: stop does nothing when completed', () => {
      const config = createConfig();
      const vm = new HeroCardVM(config);
      vm.setCard('card-1', 'ran');
      vm.complete();
      vi.clearAllMocks();

      vm.stop();

      expect(config.onStop).not.toHaveBeenCalled();
    });
  });

  // ===========================================================================
  // Complete and Clear Tests
  // ===========================================================================

  describe('Complete and Clear', () => {
    it('test_complete_and_clear: completes then clears', () => {
      const config = createConfig();
      const vm = new HeroCardVM(config);
      vm.setCard('card-1', 'ran', 0);
      vm.tick(5000);

      vm.completeAndClear();

      expect(config.onComplete).toHaveBeenCalledWith('card-1', 5000);
      expect(vm.state).toBe('idle');
      expect(vm.cardId).toBeNull();
    });

    it('test_complete_and_clear_explicit_time: uses explicit time', () => {
      const config = createConfig();
      const vm = new HeroCardVM(config);
      vm.setCard('card-1', 'ran', 0);
      vm.tick(5000);

      vm.completeAndClear(7500);

      expect(config.onComplete).toHaveBeenCalledWith('card-1', 7500);
    });
  });

  // ===========================================================================
  // State Accessors Tests
  // ===========================================================================

  describe('State Accessors', () => {
    it('test_is_idle_when_no_card: isIdle is true when no card', () => {
      const vm = new HeroCardVM();

      expect(vm.isIdle).toBe(true);
      expect(vm.isActive).toBe(false);
      expect(vm.isCompleted).toBe(false);
    });

    it('test_is_active_when_running: isActive is true when running', () => {
      const vm = new HeroCardVM();
      vm.setCard('card-1', 'ran');

      expect(vm.isIdle).toBe(false);
      expect(vm.isActive).toBe(true);
      expect(vm.isCompleted).toBe(false);
    });

    it('test_is_completed_when_done: isCompleted is true when done', () => {
      const vm = new HeroCardVM();
      vm.setCard('card-1', 'ran');
      vm.complete();

      expect(vm.isIdle).toBe(false);
      expect(vm.isActive).toBe(false);
      expect(vm.isCompleted).toBe(true);
    });

    it('test_has_card: hasCard reflects card presence', () => {
      const vm = new HeroCardVM();

      expect(vm.hasCard).toBe(false);

      vm.setCard('card-1', 'ran');
      expect(vm.hasCard).toBe(true);

      vm.clearCard();
      expect(vm.hasCard).toBe(false);
    });
  });

  // ===========================================================================
  // Type Helper Tests
  // ===========================================================================

  describe('Type Helpers', () => {
    it('test_is_command: isCommand for ran type', () => {
      const vm = new HeroCardVM();
      vm.setCard('card-1', 'ran');

      expect(vm.isCommand).toBe(true);
      expect(vm.isThought).toBe(false);
    });

    it('test_is_thought: isThought for thought type', () => {
      const vm = new HeroCardVM();
      vm.setCard('card-1', 'thought');

      expect(vm.isThought).toBe(true);
      expect(vm.isCommand).toBe(false);
    });

    it('test_is_edit: isEdit for edited type', () => {
      const vm = new HeroCardVM();
      vm.setCard('card-1', 'edited');

      expect(vm.isEdit).toBe(true);
    });

    it('test_is_read: isRead for read type', () => {
      const vm = new HeroCardVM();
      vm.setCard('card-1', 'read');

      expect(vm.isRead).toBe(true);
    });

    it('test_is_delete: isDelete for deleted type', () => {
      const vm = new HeroCardVM();
      vm.setCard('card-1', 'deleted');

      expect(vm.isDelete).toBe(true);
    });
  });

  // ===========================================================================
  // Threshold Tests
  // ===========================================================================

  describe('Time Threshold', () => {
    it('test_has_exceeded_true: returns true when exceeded', () => {
      const vm = new HeroCardVM();
      vm.setCard('card-1', 'ran', 0);
      vm.tick(5000);

      expect(vm.hasExceeded(4000)).toBe(true);
    });

    it('test_has_exceeded_false: returns false when not exceeded', () => {
      const vm = new HeroCardVM();
      vm.setCard('card-1', 'ran', 0);
      vm.tick(5000);

      expect(vm.hasExceeded(6000)).toBe(false);
    });

    it('test_has_exceeded_equal: returns false when equal', () => {
      const vm = new HeroCardVM();
      vm.setCard('card-1', 'ran', 0);
      vm.tick(5000);

      expect(vm.hasExceeded(5000)).toBe(false);
    });
  });

  // ===========================================================================
  // Summary Tests
  // ===========================================================================

  describe('Summary', () => {
    it('test_summary_idle: returns idle when no card', () => {
      const vm = new HeroCardVM();

      expect(vm.summary).toBe('idle');
    });

    it('test_summary_active: includes card info when active', () => {
      const vm = new HeroCardVM();
      vm.setCard('card-1', 'ran', 0);
      vm.tick(5000);

      const summary = vm.summary;
      expect(summary).toContain('ran');
      expect(summary).toContain('card-1');
      expect(summary).toContain('active');
      expect(summary).toContain('00:05');
    });

    it('test_summary_docked: includes docked when docked', () => {
      const vm = new HeroCardVM();
      vm.setCard('card-1', 'ran');
      vm.dock();

      expect(vm.summary).toContain('docked');
    });

    it('test_summary_completed: shows completed state', () => {
      const vm = new HeroCardVM();
      vm.setCard('card-1', 'ran', 0);
      vm.tick(5000);
      vm.complete();

      expect(vm.summary).toContain('completed');
    });
  });

  // ===========================================================================
  // Edge Cases Tests
  // ===========================================================================

  describe('Edge Cases', () => {
    it('test_no_card_operations: operations on no card are safe', () => {
      const vm = new HeroCardVM();

      // All these should be no-ops or return safe values
      vm.tick();
      vm.stop();
      vm.complete();
      vm.dock();
      vm.undock();

      expect(vm.state).toBe('idle');
    });

    it('test_rapid_set_cards: rapid card changes work correctly', () => {
      const vm = new HeroCardVM();

      const types: ActivityCardType[] = [
        'ran',
        'thought',
        'edited',
        'read',
        'deleted',
        'completed',
        'user',
      ];

      for (const type of types) {
        vm.setCard(`card-${type}`, type);
        expect(vm.cardType).toBe(type);
        expect(vm.state).toBe('active');
      }
    });

    it('test_rapid_dock_undock: rapid docking changes work correctly', () => {
      const vm = new HeroCardVM();
      vm.setCard('card-1', 'ran');

      for (let i = 0; i < 100; i++) {
        if (i % 2 === 0) {
          vm.dock();
        } else {
          vm.undock();
        }
      }

      // Last operation was dock (i=99 is odd, so undock was last)
      expect(vm.isDocked).toBe(false);
    });

    it('test_rapid_ticks: rapid tick updates work correctly', () => {
      const vm = new HeroCardVM();
      vm.setCard('card-1', 'ran', 0);

      for (let i = 0; i < 1000; i++) {
        vm.tick(i * 10);
      }

      expect(vm.elapsedMs).toBe(9990);
    });

    it('test_complete_then_set_new: can set new card after completion', () => {
      const vm = new HeroCardVM();

      vm.setCard('card-1', 'ran', 0);
      vm.tick(5000);
      vm.complete();

      expect(vm.state).toBe('completed');

      vm.setCard('card-2', 'thought');

      expect(vm.cardId).toBe('card-2');
      expect(vm.state).toBe('active');
      expect(vm.elapsedMs).toBe(0);
    });

    it('test_very_long_duration: handles very long durations', () => {
      const vm = new HeroCardVM();
      vm.setCard('card-1', 'ran', 0);
      vm.tick(86400000); // 24 hours

      expect(vm.elapsedMs).toBe(86400000);
      expect(vm.displayTime).toBe('1440:00'); // 24 hours in minutes
    });

    it('test_sub_millisecond_precision_not_needed: handles regular precision', () => {
      const vm = new HeroCardVM();
      vm.setCard('card-1', 'ran', 0);

      // Sub-millisecond differences are preserved in elapsedMs (as floats)
      // but the displayTime formatting floors to whole seconds
      vm.tick(1000.5);
      expect(vm.elapsedMs).toBe(1000.5);
      expect(vm.displayTime).toBe('00:01'); // Formatted still shows 1 second

      vm.tick(1999.9);
      expect(vm.elapsedMs).toBe(1999.9);
      expect(vm.displayTime).toBe('00:01'); // Still 1 second until 2000ms
    });

    it('test_empty_string_card_id: handles empty string card ID', () => {
      const vm = new HeroCardVM();

      vm.setCard('', 'ran');

      expect(vm.cardId).toBe('');
      expect(vm.hasCard).toBe(true);
    });

    it('test_whitespace_card_id: handles whitespace card ID', () => {
      const vm = new HeroCardVM();

      vm.setCard('   ', 'ran');

      expect(vm.cardId).toBe('   ');
    });
  });

  // ===========================================================================
  // Integration Tests
  // ===========================================================================

  describe('Integration Tests', () => {
    it('test_typical_ran_lifecycle: typical ran card lifecycle', () => {
      const config = createConfig();
      const vm = new HeroCardVM(config);

      // 1. Card is set when command starts
      vm.setCard('cmd-1', 'ran', 0);
      expect(vm.state).toBe('active');
      expect(vm.canStop).toBe(true);
      expect(config.onCardChange).toHaveBeenCalledWith('cmd-1', 'ran');

      // 2. Time passes
      vm.tick(1000);
      expect(vm.displayTime).toBe('00:01');

      vm.tick(2000);
      expect(vm.displayTime).toBe('00:02');

      // 3. Card scrolls out of view, gets docked
      vm.dock();
      expect(vm.isDocked).toBe(true);
      expect(config.onDockChange).toHaveBeenCalledWith(true);

      // 4. More time passes
      vm.tick(5000);
      expect(vm.displayTime).toBe('00:05');

      // 5. Command completes
      vm.complete();
      expect(vm.state).toBe('completed');
      expect(vm.canStop).toBe(false);
      expect(config.onComplete).toHaveBeenCalledWith('cmd-1', 5000);

      // 6. Time is frozen
      vm.tick(10000);
      expect(vm.displayTime).toBe('00:05');

      // 7. Card transitions to regular timeline card
      vm.clearCard();
      expect(vm.state).toBe('idle');
      expect(vm.hasCard).toBe(false);
    });

    it('test_stop_workflow: user stops a running command', () => {
      const config = createConfig();
      const vm = new HeroCardVM(config);

      // 1. Command starts
      vm.setCard('cmd-1', 'ran', 0);
      vm.tick(30000); // 30 seconds

      // 2. User clicks stop
      expect(vm.canStop).toBe(true);
      vm.stop();
      expect(config.onStop).toHaveBeenCalledWith('cmd-1');

      // 3. External handler processes stop and completes
      vm.complete();
      expect(vm.state).toBe('completed');

      // 4. Frozen at 30 seconds
      expect(vm.displayTime).toBe('00:30');
    });

    it('test_thought_lifecycle: thought card lifecycle', () => {
      const vm = new HeroCardVM();

      // 1. Thought card - cannot be stopped
      vm.setCard('thought-1', 'thought', 0);
      expect(vm.canStop).toBe(false);
      expect(vm.isThought).toBe(true);

      // 2. Time passes
      vm.tick(10000);
      expect(vm.displayTime).toBe('00:10');

      // 3. Completes
      vm.complete();
      expect(vm.displayTime).toBe('00:10');
    });

    it('test_multiple_cards_sequential: multiple cards in sequence', () => {
      const config = createConfig();
      const vm = new HeroCardVM(config);

      // Card 1
      vm.setCard('card-1', 'ran', 0);
      vm.tick(5000);
      vm.complete();

      expect(vm.elapsedMs).toBe(5000);

      // Card 2
      vm.setCard('card-2', 'thought', 0);
      expect(vm.elapsedMs).toBe(0); // Reset

      vm.tick(3000);
      vm.complete();

      expect(vm.elapsedMs).toBe(3000);

      // Card 3
      vm.setCard('card-3', 'edited', 0);
      expect(vm.elapsedMs).toBe(0); // Reset again
    });

    it('test_docking_through_lifecycle: docking behavior through lifecycle', () => {
      const vm = new HeroCardVM();

      // Active card
      vm.setCard('card-1', 'ran');
      expect(vm.isDocked).toBe(false);

      // User scrolls, card docks
      vm.dock();
      expect(vm.isDocked).toBe(true);

      // User scrolls back, card undocks
      vm.undock();
      expect(vm.isDocked).toBe(false);

      // User scrolls again
      vm.dock();

      // Card completes while docked
      vm.complete();
      expect(vm.isDocked).toBe(true); // Still docked

      // Clear resets docking
      vm.clearCard();
      expect(vm.isDocked).toBe(false);
    });
  });

  // ===========================================================================
  // Callback Tests
  // ===========================================================================

  describe('Callbacks', () => {
    it('test_all_callbacks_optional: works without callbacks', () => {
      const vm = new HeroCardVM({});

      // None of these should throw
      vm.setCard('card-1', 'ran');
      vm.dock();
      vm.stop();
      vm.complete();
      vm.clearCard();
    });

    it('test_callback_order_on_set: callback fires on set', () => {
      const calls: string[] = [];
      const config: HeroCardConfig = {
        onCardChange: () => calls.push('onCardChange'),
      };
      const vm = new HeroCardVM(config);

      vm.setCard('card-1', 'ran');

      expect(calls).toEqual(['onCardChange']);
    });

    it('test_callback_order_on_complete_and_clear: callbacks fire in order', () => {
      const calls: string[] = [];
      const config: HeroCardConfig = {
        onComplete: () => calls.push('onComplete'),
        onCardChange: () => calls.push('onCardChange'),
      };
      const vm = new HeroCardVM(config);

      vm.setCard('card-1', 'ran');
      calls.length = 0;

      vm.completeAndClear();

      expect(calls).toEqual(['onComplete', 'onCardChange']);
    });
  });

  // ===========================================================================
  // Boundary Tests
  // ===========================================================================

  describe('Boundary Tests', () => {
    it('test_max_safe_integer_time: handles max safe integer', () => {
      const vm = new HeroCardVM();
      vm.setCard('card-1', 'ran', 0);

      vm.tick(Number.MAX_SAFE_INTEGER);

      expect(vm.elapsedMs).toBe(Number.MAX_SAFE_INTEGER);
      // Display might be huge but shouldn't crash
      expect(typeof vm.displayTime).toBe('string');
    });

    it('test_zero_start_time: handles zero start time', () => {
      const vm = new HeroCardVM();
      vm.setCard('card-1', 'ran', 0);

      vm.tick(1000);

      expect(vm.elapsedMs).toBe(1000);
    });

    it('test_negative_start_time: handles negative start time', () => {
      const vm = new HeroCardVM();
      vm.setCard('card-1', 'ran', -1000);

      vm.tick(0);

      expect(vm.elapsedMs).toBe(1000);
    });

    it('test_complete_with_zero_time: complete with zero final time', () => {
      const vm = new HeroCardVM();
      vm.setCard('card-1', 'ran', 0);
      vm.tick(5000);

      vm.complete(0);

      expect(vm.elapsedMs).toBe(0);
    });
  });

  // ===========================================================================
  // State Transition Tests
  // ===========================================================================

  describe('State Transitions', () => {
    it('test_idle_to_active: transitions from idle to active', () => {
      const vm = new HeroCardVM();
      expect(vm.state).toBe('idle');

      vm.setCard('card-1', 'ran');

      expect(vm.state).toBe('active');
    });

    it('test_active_to_completed: transitions from active to completed', () => {
      const vm = new HeroCardVM();
      vm.setCard('card-1', 'ran');
      expect(vm.state).toBe('active');

      vm.complete();

      expect(vm.state).toBe('completed');
    });

    it('test_active_to_idle: transitions from active to idle', () => {
      const vm = new HeroCardVM();
      vm.setCard('card-1', 'ran');

      vm.clearCard();

      expect(vm.state).toBe('idle');
    });

    it('test_completed_to_idle: transitions from completed to idle', () => {
      const vm = new HeroCardVM();
      vm.setCard('card-1', 'ran');
      vm.complete();

      vm.clearCard();

      expect(vm.state).toBe('idle');
    });

    it('test_completed_to_active: transitions from completed to active', () => {
      const vm = new HeroCardVM();
      vm.setCard('card-1', 'ran');
      vm.complete();

      vm.setCard('card-2', 'thought');

      expect(vm.state).toBe('active');
    });

    it('test_idle_to_idle: idle stays idle', () => {
      const vm = new HeroCardVM();

      vm.clearCard();
      vm.clearCard();

      expect(vm.state).toBe('idle');
    });

    it('test_cannot_complete_idle: cannot complete from idle', () => {
      const vm = new HeroCardVM();

      vm.complete();

      expect(vm.state).toBe('idle');
    });

    it('test_cannot_complete_twice: cannot complete from completed', () => {
      const config = createConfig();
      const vm = new HeroCardVM(config);
      vm.setCard('card-1', 'ran', 0);
      vm.tick(5000);
      vm.complete();
      vi.clearAllMocks();

      vm.complete(10000);

      expect(vm.elapsedMs).toBe(5000); // Still original
      expect(config.onComplete).not.toHaveBeenCalled();
    });
  });
});
