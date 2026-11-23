/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * M0.6: ActivityTimeline Component Tests
 *
 * Comprehensive test suite for the ActivityTimeline component covering:
 * - Rendering from ActivityTimelineVM state
 * - Connection status indicators
 * - Fork point visualization
 * - Auto-follow behavior
 * - Event selection
 *
 * **Verification Requirements**:
 * - test_activity_timeline_renders_from_vm: Verifies ActivityTimeline component renders ActivityTimelineVM state
 */

import { createSignal } from 'solid-js';
import { describe, it, expect, vi, afterEach } from 'vitest';
import { render, screen, cleanup, fireEvent, waitFor } from '@solidjs/testing-library';

import { ActivityTimelineView, type ActivityTimelineViewProps } from '../ActivityTimeline';
import { ActivityTimelineVM, type ActivityCard } from '~/viewmodel/activity-timeline-vm';

const virtualScrollTestHooks = vi.hoisted(() => {
  const updateVisibleRange = vi.fn();
  const useVirtualScroll = () => ({
    visibleRange: () => ({ start: 0, end: 10 }),
    visibleIndices: () => [0, 1, 2, 3, 4, 5, 6, 7, 8, 9],
    isItemVisible: () => true,
    registerItem: vi.fn(),
    getItemHeight: () => 100,
    getItemOffset: (index: number) => index * 100,
    totalHeight: () => 1000,
    scrollToIndex: vi.fn(),
    updateVisibleRange,
  });
  return { updateVisibleRange, useVirtualScroll };
});

const accessibilityTestHooks = vi.hoisted(() => {
  const announce = vi.fn();
  const generateNewActivityAnnouncement = vi.fn(
    (type: string, summary: string) => `${type}: ${summary}`,
  );

  return { announce, generateNewActivityAnnouncement };
});

// Mock the hooks and child components to isolate the timeline tests
vi.mock('~/hooks/useActivityTimeline', () => ({
  useActivityTimeline: vi.fn(() => ({
    timeline: () => new ActivityTimelineVM({}),
    isLoading: () => false,
    error: () => null,
    connectionState: () => 'connected',
    updateTrigger: () => 0,
    reconnect: vi.fn(),
  })),
}));

// Mock accessibility hooks
vi.mock('~/hooks/useAccessibility', () => ({
  useReducedMotion: () => ({
    prefersReducedMotion: () => false,
  }),
  useFocusManagement: () => ({
    focusedIndex: () => -1,
    setFocusedIndex: vi.fn(),
    focusNext: vi.fn(),
    focusPrevious: vi.fn(),
    focusFirst: vi.fn(),
    focusLast: vi.fn(),
    clearFocus: vi.fn(),
    isFocused: () => false,
  }),
  useKeyboardNavigation: () => ({
    handleKeyDown: vi.fn(),
  }),
  useScreenReaderAnnouncements: () => ({
    announce: accessibilityTestHooks.announce,
    clear: vi.fn(),
    currentAnnouncement: () => '',
    currentPoliteness: () => 'polite',
  }),
  generateCardAriaLabel: (
    type: string,
    title: string,
    timestamp: string,
    index: number,
    total: number,
  ) => `${type}: ${title}. ${timestamp}. Item ${index} of ${total}.`,
  generateNewActivityAnnouncement: accessibilityTestHooks.generateNewActivityAnnouncement,
}));

// Mock virtual scroll hook
vi.mock('~/hooks/useVirtualScroll', () => ({
  useVirtualScroll: virtualScrollTestHooks.useVirtualScroll,
}));

vi.mock('@agent-harbor/webui-shared/hooks/useVirtualScroll', () => ({
  useVirtualScroll: virtualScrollTestHooks.useVirtualScroll,
}));

// Mock child card components
vi.mock('../cards/ThoughtCard', () => ({
  ThoughtCard: (props: any) => (
    <div data-testid="thought-card" data-timestamp={props.timestamp}>
      {props.thought}
    </div>
  ),
}));

vi.mock('../cards/RanCard', () => ({
  RanCard: (props: any) => (
    <div data-testid="ran-card" data-timestamp={props.timestamp}>
      {props.command}
    </div>
  ),
}));

describe('M0.6: ActivityTimeline Component Tests', () => {
  // Helper to create test cards
  const createTestCard = (overrides: Partial<ActivityCard> = {}): ActivityCard => ({
    id: `card-${Math.random().toString(36).slice(2, 7)}`,
    type: 'thought',
    timestamp: new Date('2025-01-26T10:00:00Z'),
    content: { text: 'Test thought content' },
    ...overrides,
  });

  // Helper to create a timeline VM with cards
  const createTimelineWithCards = (cards: ActivityCard[]): ActivityTimelineVM => {
    const vm = new ActivityTimelineVM({});
    cards.forEach(card => vm.addCard(card));
    return vm;
  };

  // Default view props
  const createViewProps = (
    overrides: Partial<ActivityTimelineViewProps> = {},
  ): ActivityTimelineViewProps => ({
    timeline: new ActivityTimelineVM({}),
    isLoading: false,
    connectionState: 'connected',
    error: null,
    isAutoFollowPaused: false,
    unseenEventCount: 0,
    onEventSelect: vi.fn(),
    onJumpToLatest: vi.fn(),
    onScroll: vi.fn(),
    ...overrides,
  });

  afterEach(() => {
    virtualScrollTestHooks.updateVisibleRange.mockClear();
    accessibilityTestHooks.announce.mockClear();
    accessibilityTestHooks.generateNewActivityAnnouncement.mockClear();
    cleanup();
  });

  describe('Basic Rendering', () => {
    it('test_activity_timeline_renders_from_vm', () => {
      // Verifies ActivityTimeline component renders ActivityTimelineVM state
      const cards: ActivityCard[] = [
        createTestCard({
          id: 'card-1',
          type: 'thought',
          content: { text: 'First thought' },
        }),
        createTestCard({
          id: 'card-2',
          type: 'ran',
          content: { command: 'npm test', output: 'Tests passed', exitCode: 0 },
        }),
        createTestCard({
          id: 'card-3',
          type: 'thought',
          content: { text: 'Second thought' },
        }),
      ];

      const timeline = createTimelineWithCards(cards);
      const props = createViewProps({ timeline });

      render(() => <ActivityTimelineView {...props} />);

      // Should render the timeline container
      const container = screen.getByTestId('activity-timeline');
      expect(container).toBeTruthy();

      // Should render all cards from the VM
      expect(timeline.cardCount).toBe(3);

      // Should render the scroll container
      const scrollContainer = screen.getByTestId('activity-timeline-scroll-container');
      expect(scrollContainer).toBeTruthy();
    });

    it('renders empty state when no cards', () => {
      const timeline = new ActivityTimelineVM({});
      const props = createViewProps({ timeline, isLoading: false });

      render(() => <ActivityTimelineView {...props} />);

      // Should show empty state
      const container = screen.getByTestId('activity-timeline');
      expect(container.textContent).toContain('Waiting for agent activity');
    });

    it('renders loading indicator when loading', () => {
      const timeline = new ActivityTimelineVM({});
      const props = createViewProps({ timeline, isLoading: true });

      render(() => <ActivityTimelineView {...props} />);

      // Should show loading indicator
      const loadingIndicator = screen.getByTestId('loading-indicator');
      expect(loadingIndicator).toBeTruthy();
    });

    it('does not cover hydrated activity with the loading overlay while live SSE connects', () => {
      const timeline = createTimelineWithCards([
        createTestCard({
          id: 'card-dogfood-hydrated',
          type: 'thought',
          content: { text: 'Dogfood session activity is already available' },
        }),
      ]);
      const props = createViewProps({ timeline, isLoading: true });

      render(() => <ActivityTimelineView {...props} />);

      expect(screen.queryByTestId('loading-indicator')).toBeNull();
      expect(screen.getByText('Dogfood session activity is already available')).toBeTruthy();
    });

    it('renders orchestration cards from durable timeline hydration', () => {
      const timeline = createTimelineWithCards([
        createTestCard({
          id: 'card-orchestration-session-metadata',
          type: 'orchestration',
          timestamp: new Date('2025-01-01T00:00:00Z'),
          content: {
            kind: 'session_metadata',
            description: 'Agent Harbor foreground session metadata',
            targetSessionId: 'session-123',
          },
        }),
      ]);
      const props = createViewProps({ timeline, isLoading: false });

      render(() => <ActivityTimelineView {...props} />);

      const activityCard = screen.getByTestId('activity-card');
      const card = screen.getByTestId('orchestration-card');
      expect(card).toBeTruthy();
      expect(activityCard.textContent).toContain('session metadata');
      expect(card.textContent).toContain('Agent Harbor foreground session metadata');
      expect(card.textContent).toContain('session-123');
    });
  });

  describe('Connection Status', () => {
    it('shows error connection status badge when error', () => {
      const timeline = new ActivityTimelineVM({});
      const props = createViewProps({
        timeline,
        connectionState: 'error',
        error: new Error('Connection failed'),
      });

      render(() => <ActivityTimelineView {...props} />);

      // Should show error badge
      const badge = screen.getByTestId('connection-status-badge');
      expect(badge).toBeTruthy();
      expect(badge.textContent).toContain('Connection Error');
    });

    it('shows reconnecting status badge when reconnecting', () => {
      const timeline = new ActivityTimelineVM({});
      const props = createViewProps({
        timeline,
        connectionState: 'reconnecting',
      });

      render(() => <ActivityTimelineView {...props} />);

      // Should show reconnecting badge
      const badge = screen.getByTestId('connection-status-badge');
      expect(badge).toBeTruthy();
      expect(badge.textContent).toContain('Reconnecting');
    });

    it('does not show badge when connected', () => {
      const timeline = new ActivityTimelineVM({});
      const props = createViewProps({
        timeline,
        connectionState: 'connected',
      });

      render(() => <ActivityTimelineView {...props} />);

      // Should not show badge for connected state
      const badge = screen.queryByTestId('connection-status-badge');
      expect(badge).toBeFalsy();
    });

    it('displays error message when error exists', () => {
      const timeline = new ActivityTimelineVM({});
      const error = new Error('Network timeout');
      const props = createViewProps({
        timeline,
        connectionState: 'error',
        error,
      });

      render(() => <ActivityTimelineView {...props} />);

      // Should show error message
      const container = screen.getByTestId('activity-timeline');
      expect(container.textContent).toContain('Network timeout');
    });
  });

  describe('Fork Point Visualization', () => {
    it('shows fork point indicator when fork is set', () => {
      const cards: ActivityCard[] = [
        createTestCard({ id: 'card-1' }),
        createTestCard({ id: 'card-2' }),
        createTestCard({ id: 'card-3' }),
      ];

      const timeline = createTimelineWithCards(cards);
      timeline.setForkPosition(1); // Fork after second card

      const props = createViewProps({ timeline });

      render(() => <ActivityTimelineView {...props} />);

      // Should show fork indicator
      const container = screen.getByTestId('activity-timeline');
      expect(container.textContent).toContain('Fork Point');
    });

    it('dims cards after fork point', () => {
      const cards: ActivityCard[] = [
        createTestCard({ id: 'card-1' }),
        createTestCard({ id: 'card-2' }),
        createTestCard({ id: 'card-3' }),
      ];

      const timeline = createTimelineWithCards(cards);
      timeline.setForkPosition(0); // Fork after first card

      // Cards after fork should be dimmed
      expect(timeline.isCardDimmed('card-1')).toBe(false);
      expect(timeline.isCardDimmed('card-2')).toBe(true);
      expect(timeline.isCardDimmed('card-3')).toBe(true);
    });

    it('does not show fork indicator when no fork', () => {
      const cards: ActivityCard[] = [
        createTestCard({ id: 'card-1' }),
        createTestCard({ id: 'card-2' }),
      ];

      const timeline = createTimelineWithCards(cards);
      // No fork set

      const props = createViewProps({ timeline });

      render(() => <ActivityTimelineView {...props} />);

      // Should not show fork indicator
      const container = screen.getByTestId('activity-timeline');
      expect(container.textContent).not.toContain('Fork Point');
    });

    it('reports the selected timeline moment when a branch point is clicked', async () => {
      const cards: ActivityCard[] = [
        createTestCard({ id: 'moment-1' }),
        createTestCard({ id: 'moment-2' }),
        createTestCard({ id: 'moment-3' }),
      ];
      const timeline = createTimelineWithCards(cards);
      const onBranch = vi.fn();
      const props = createViewProps({ timeline, onBranch });

      render(() => <ActivityTimelineView {...props} />);

      const branchPoint = document.querySelector(
        '[data-testid="branch-insertion-point"][data-position="2"]',
      );
      expect(branchPoint).toBeTruthy();
      await fireEvent.mouseEnter(branchPoint!);
      await fireEvent.click(screen.getByTestId('branch-insertion-button'));

      expect(onBranch).toHaveBeenCalledOnce();
      expect(onBranch).toHaveBeenCalledWith(2, 'moment-2');
    });
  });

  describe('Auto-Follow Behavior', () => {
    it('shows jump to latest button when auto-follow paused', () => {
      const cards: ActivityCard[] = [createTestCard({ id: 'card-1' })];

      const timeline = createTimelineWithCards(cards);
      const props = createViewProps({
        timeline,
        isAutoFollowPaused: true,
      });

      render(() => <ActivityTimelineView {...props} />);

      // Should show jump to latest button
      const jumpButton = screen.getByTestId('jump-to-latest-button');
      expect(jumpButton).toBeTruthy();
      // Small: the arrow only, the words are its tooltip (operator, 2026-11-23).
      expect(jumpButton.textContent).not.toContain('Jump to latest');
      expect(jumpButton.getAttribute('title')).toBe('Jump to latest');
    });

    it('does not show jump button when auto-follow active', () => {
      const cards: ActivityCard[] = [createTestCard({ id: 'card-1' })];

      const timeline = createTimelineWithCards(cards);
      const props = createViewProps({
        timeline,
        isAutoFollowPaused: false,
      });

      render(() => <ActivityTimelineView {...props} />);

      // Should not show jump to latest button
      const jumpButton = screen.queryByTestId('jump-to-latest-button');
      expect(jumpButton).toBeFalsy();
    });

    it('calls onJumpToLatest when button clicked', async () => {
      const cards: ActivityCard[] = [createTestCard({ id: 'card-1' })];

      const timeline = createTimelineWithCards(cards);
      const onJumpToLatest = vi.fn();
      const props = createViewProps({
        timeline,
        isAutoFollowPaused: true,
        onJumpToLatest,
      });

      render(() => <ActivityTimelineView {...props} />);

      const jumpButton = screen.getByTestId('jump-to-latest-button');
      await fireEvent.click(jumpButton);

      expect(onJumpToLatest).toHaveBeenCalledTimes(1);
    });

    it('does not show jump button when timeline is empty', () => {
      const timeline = new ActivityTimelineVM({});
      const props = createViewProps({
        timeline,
        isAutoFollowPaused: true,
      });

      render(() => <ActivityTimelineView {...props} />);

      // Should not show jump button when empty (even if paused)
      const jumpButton = screen.queryByTestId('jump-to-latest-button');
      expect(jumpButton).toBeFalsy();
    });
  });

  describe('Event Selection', () => {
    // Rows are not selectable: a click neither selects the row nor gives it the
    // focus that scrolled the feed back to it (operator, 2026-11-21).
    it('does not select or focus a row when it is clicked', async () => {
      const cards: ActivityCard[] = [
        createTestCard({ id: 'card-1', type: 'thought', content: { text: 'Test' } }),
      ];

      const timeline = createTimelineWithCards(cards);
      const onEventSelect = vi.fn();
      const props = createViewProps({
        timeline,
        onEventSelect,
      });

      render(() => <ActivityTimelineView {...props} />);

      // Find and click the card wrapper
      const cardWrapper = document.querySelector('[data-card-id="card-1"]');
      expect(cardWrapper).toBeTruthy();

      await fireEvent.click(cardWrapper!);
      await fireEvent.focus(cardWrapper!);

      expect(onEventSelect).not.toHaveBeenCalled();
      expect(cardWrapper!.getAttribute('tabindex')).toBe('-1');
    });
  });

  describe('Scroll Handling', () => {
    it('calls onScroll when scroll container scrolls', async () => {
      const cards: ActivityCard[] = [createTestCard({ id: 'card-1' })];

      const timeline = createTimelineWithCards(cards);
      const onScroll = vi.fn();
      const props = createViewProps({
        timeline,
        onScroll,
      });

      render(() => <ActivityTimelineView {...props} />);

      const scrollContainer = screen.getByTestId('activity-timeline-scroll-container');

      // Simulate scroll event
      await fireEvent.scroll(scrollContainer, { target: { scrollTop: 100 } });

      expect(onScroll).toHaveBeenCalled();
    });
  });

  describe('Card Type Rendering', () => {
    it('test_card_types_render_correctly', () => {
      // Verifies each card type renders appropriate content
      const cards: ActivityCard[] = [
        createTestCard({
          id: 'thought-card',
          type: 'thought',
          content: { text: 'Thinking about the problem' },
        }),
        createTestCard({
          id: 'ran-card',
          type: 'ran',
          content: { command: 'npm test', output: 'Success', exitCode: 0, duration: 1000 },
        }),
        createTestCard({
          id: 'edited-card',
          type: 'edited',
          content: { files: [{ path: 'src/test.ts', additions: 10, deletions: 2 }] },
        }),
        createTestCard({
          id: 'read-card',
          type: 'read',
          content: { files: [{ path: 'README.md' }] },
        }),
        createTestCard({
          id: 'user-card',
          type: 'user',
          content: { message: 'User instruction', isConfirmed: true },
        }),
        createTestCard({
          id: 'completed-card',
          type: 'completed',
          content: { summary: 'Task done', accomplishments: ['Feature added'] },
        }),
      ];

      const timeline = createTimelineWithCards(cards);
      const props = createViewProps({ timeline });

      render(() => <ActivityTimelineView {...props} />);

      // Each card type should be present in the timeline
      expect(timeline.getCardsByType('thought').length).toBe(1);
      expect(timeline.getCardsByType('ran').length).toBe(1);
      expect(timeline.getCardsByType('edited').length).toBe(1);
      expect(timeline.getCardsByType('read').length).toBe(1);
      expect(timeline.getCardsByType('user').length).toBe(1);
      expect(timeline.getCardsByType('completed').length).toBe(1);
    });
  });

  describe('Styling', () => {
    it('applies Agent Harbor design system colors', () => {
      const timeline = new ActivityTimelineVM({});
      const props = createViewProps({ timeline });

      render(() => <ActivityTimelineView {...props} />);

      const container = screen.getByTestId('activity-timeline');

      // Flush with the column it sits in (the operator, 2026-11-19: one
      // background, subtle borders between sections): no card of its own.
      expect(container.classList.contains('bg-transparent')).toBe(true);
      expect(container.classList.contains('border')).toBe(false);
      expect(container.classList.contains('rounded-lg')).toBe(false);
    });
  });

  // ===========================================================================
  // M13: Accessibility Tests
  // ===========================================================================

  describe('M13: Accessibility', () => {
    it('test_timeline_has_feed_role', () => {
      // Verifies timeline uses role="feed" for accessibility
      const timeline = new ActivityTimelineVM({});
      const props = createViewProps({ timeline });

      render(() => <ActivityTimelineView {...props} />);

      const scrollContainer = screen.getByTestId('activity-timeline-scroll-container');
      expect(scrollContainer.getAttribute('role')).toBe('feed');
    });

    it('test_timeline_has_aria_busy_when_loading', () => {
      // Verifies aria-busy is set when loading
      const timeline = new ActivityTimelineVM({});
      const props = createViewProps({ timeline, isLoading: true });

      render(() => <ActivityTimelineView {...props} />);

      const scrollContainer = screen.getByTestId('activity-timeline-scroll-container');
      expect(scrollContainer.getAttribute('aria-busy')).toBe('true');
    });

    it('test_timeline_has_aria_label', () => {
      // Verifies timeline has accessible label
      const timeline = new ActivityTimelineVM({});
      const props = createViewProps({ timeline });

      render(() => <ActivityTimelineView {...props} />);

      const scrollContainer = screen.getByTestId('activity-timeline-scroll-container');
      expect(scrollContainer.getAttribute('aria-label')).toBe('Agent activity timeline');
    });

    it('test_cards_have_article_role', () => {
      // Verifies activity cards use role="article"
      const cards: ActivityCard[] = [
        createTestCard({ id: 'card-1', type: 'thought', content: { text: 'Test' } }),
      ];

      const timeline = createTimelineWithCards(cards);
      const props = createViewProps({ timeline });

      render(() => <ActivityTimelineView {...props} />);

      const cardWrapper = document.querySelector('[data-card-id="card-1"]');
      expect(cardWrapper).toBeTruthy();
      expect(cardWrapper?.getAttribute('role')).toBe('article');
    });

    it('test_cards_have_aria_posinset_and_setsize', () => {
      // Verifies cards have position information for screen readers
      const cards: ActivityCard[] = [
        createTestCard({ id: 'card-1' }),
        createTestCard({ id: 'card-2' }),
        createTestCard({ id: 'card-3' }),
      ];

      const timeline = createTimelineWithCards(cards);
      const props = createViewProps({ timeline });

      render(() => <ActivityTimelineView {...props} />);

      const card1 = document.querySelector('[data-card-id="card-1"]');
      expect(card1?.getAttribute('aria-posinset')).toBe('1');
      expect(card1?.getAttribute('aria-setsize')).toBe('3');

      const card2 = document.querySelector('[data-card-id="card-2"]');
      expect(card2?.getAttribute('aria-posinset')).toBe('2');
      expect(card2?.getAttribute('aria-setsize')).toBe('3');
    });

    it('test_timeline_is_focusable', () => {
      // Verifies timeline can receive keyboard focus
      const timeline = new ActivityTimelineVM({});
      const props = createViewProps({ timeline });

      render(() => <ActivityTimelineView {...props} />);

      const scrollContainer = screen.getByTestId('activity-timeline-scroll-container');
      expect(scrollContainer.getAttribute('tabindex')).toBe('0');
    });

    it('test_screen_reader_announcer_exists', () => {
      // Verifies live region for announcements exists
      const timeline = new ActivityTimelineVM({});
      const props = createViewProps({ timeline });

      render(() => <ActivityTimelineView {...props} />);

      const announcer = screen.getByTestId('activity-timeline-announcer');
      expect(announcer).toBeTruthy();
      expect(announcer.getAttribute('role')).toBe('status');
      expect(announcer.getAttribute('aria-live')).toBe('polite');
      expect(announcer.getAttribute('aria-atomic')).toBe('true');
    });

    it('announces durable orchestration logs with user-facing labels', async () => {
      const timeline = new ActivityTimelineVM({});
      const [updateTrigger, setUpdateTrigger] = createSignal(0);
      const props = createViewProps({ timeline });

      render(() => <ActivityTimelineView {...props} updateTrigger={updateTrigger()} />);

      timeline.addCard(
        createTestCard({
          id: 'card-session-log',
          type: 'orchestration',
          content: {
            kind: 'session_log_info',
            description: '[codex:agent] checking the projection path',
          },
        }),
      );
      setUpdateTrigger(1);

      await waitFor(() => {
        expect(screen.getByTestId('activity-timeline-announcer').textContent).toBe(
          'New activity: session log: [codex:agent] checking the projection path',
        );
      });
      expect(screen.getByTestId('activity-timeline-announcer').textContent).not.toContain(
        'session_log_info',
      );
    });

    it('names an LLM request by its model, not its id, to a screen reader', async () => {
      const timeline = new ActivityTimelineVM({});
      const [updateTrigger, setUpdateTrigger] = createSignal(0);
      const props = createViewProps({ timeline });

      render(() => <ActivityTimelineView {...props} updateTrigger={updateTrigger()} />);

      timeline.addCard(
        createTestCard({
          id: 'card-llm',
          type: 'llm-request',
          content: { model: 'claude-sonnet-4-5-20250929', inputTokens: 1200, outputTokens: 34 },
        }),
      );
      setUpdateTrigger(1);

      await waitFor(() => {
        expect(screen.getByTestId('activity-timeline-announcer').textContent).toContain(
          'Sonnet 4.5 (1,234 tokens)',
        );
      });
      const label = document.querySelector('[data-card-id="card-llm"]')?.getAttribute('aria-label');
      expect(label).toContain('Sonnet 4.5 (1,234 tokens)');
      expect(label).not.toContain('claude-');
      expect(screen.getByTestId('activity-timeline-announcer').textContent).not.toContain(
        'claude-',
      );
    });

    it('test_error_display_has_alert_role', () => {
      // Verifies error messages use role="alert"
      const timeline = new ActivityTimelineVM({});
      const error = new Error('Connection failed');
      const props = createViewProps({ timeline, error, connectionState: 'error' });

      render(() => <ActivityTimelineView {...props} />);

      const container = screen.getByTestId('activity-timeline');
      const errorDiv = container.querySelector('[role="alert"]');
      expect(errorDiv).toBeTruthy();
    });

    it('test_loading_indicator_has_status_role', () => {
      // Verifies loading indicator is announced to screen readers
      const timeline = new ActivityTimelineVM({});
      const props = createViewProps({ timeline, isLoading: true });

      render(() => <ActivityTimelineView {...props} />);

      const loadingIndicator = screen.getByTestId('loading-indicator');
      expect(loadingIndicator.getAttribute('role')).toBe('status');
    });

    it('test_jump_button_has_aria_label', () => {
      // Verifies jump to latest button is accessible
      const cards: ActivityCard[] = [createTestCard({ id: 'card-1' })];
      const timeline = createTimelineWithCards(cards);
      const props = createViewProps({ timeline, isAutoFollowPaused: true });

      render(() => <ActivityTimelineView {...props} />);

      const jumpButton = screen.getByTestId('jump-to-latest-button');
      expect(jumpButton.getAttribute('aria-label')).toBe('Jump to latest activity');
    });

    it('test_fork_point_has_separator_role', () => {
      // Verifies fork point indicator is semantically correct
      const cards: ActivityCard[] = [
        createTestCard({ id: 'card-1' }),
        createTestCard({ id: 'card-2' }),
        createTestCard({ id: 'card-3' }),
      ];

      const timeline = createTimelineWithCards(cards);
      timeline.setForkPosition(1);

      const props = createViewProps({ timeline });

      render(() => <ActivityTimelineView {...props} />);

      const container = screen.getByTestId('activity-timeline');
      const separator = container.querySelector('[role="separator"]');
      expect(separator).toBeTruthy();
      expect(separator?.getAttribute('aria-label')).toContain('Fork point');
    });

    it('test_connection_status_has_status_role', () => {
      // Verifies connection status is announced to screen readers
      const timeline = new ActivityTimelineVM({});
      const props = createViewProps({ timeline, connectionState: 'reconnecting' });

      render(() => <ActivityTimelineView {...props} />);

      const badge = screen.getByTestId('connection-status-badge');
      expect(badge.getAttribute('role')).toBe('status');
      expect(badge.getAttribute('aria-live')).toBe('polite');
    });
  });

  // ===========================================================================
  // M16: Auto-scroll and Auto-follow View Layer Integration Tests
  // ===========================================================================

  describe('M16: Auto-scroll and Auto-follow', () => {
    it('test_auto_follow_pauses_on_scroll_up: shows paused indicator when auto-follow paused', () => {
      // Verifies isAutoFollowPaused shows the paused indicator
      const cards: ActivityCard[] = [createTestCard({ id: 'card-1' })];
      const timeline = createTimelineWithCards(cards);
      const props = createViewProps({
        timeline,
        isAutoFollowPaused: true,
      });

      render(() => <ActivityTimelineView {...props} />);

      // The Jump to latest button alone says that auto-follow is off.
      expect(screen.getByTestId('jump-to-latest-button')).toBeTruthy();
      expect(screen.queryByText('Auto-follow paused')).toBeFalsy();
    });

    it('test_auto_follow_resumes_at_bottom: hides paused indicator when auto-follow active', () => {
      // Verifies paused indicator is hidden when auto-follow is active
      const cards: ActivityCard[] = [createTestCard({ id: 'card-1' })];
      const timeline = createTimelineWithCards(cards);
      const props = createViewProps({
        timeline,
        isAutoFollowPaused: false,
      });

      render(() => <ActivityTimelineView {...props} />);

      expect(screen.queryByTestId('jump-to-latest-button')).toBeFalsy();
    });

    it('test_new_events_indicator_when_paused: shows unseen event count on jump button', () => {
      // Verifies "New events" indicator shows when paused with new events
      const cards: ActivityCard[] = [createTestCard({ id: 'card-1' })];
      const timeline = createTimelineWithCards(cards);
      const props = createViewProps({
        timeline,
        isAutoFollowPaused: true,
        unseenEventCount: 3,
      });

      render(() => <ActivityTimelineView {...props} />);

      const unseenBadge = screen.getByTestId('unseen-event-count');
      expect(unseenBadge).toBeTruthy();
      expect(unseenBadge.textContent).toBe('3');
    });

    it('does not show unseen count when zero', () => {
      const cards: ActivityCard[] = [createTestCard({ id: 'card-1' })];
      const timeline = createTimelineWithCards(cards);
      const props = createViewProps({
        timeline,
        isAutoFollowPaused: true,
        unseenEventCount: 0,
      });

      render(() => <ActivityTimelineView {...props} />);

      const unseenBadge = screen.queryByTestId('unseen-event-count');
      expect(unseenBadge).toBeFalsy();
    });

    it('jump button aria-label includes event count when unseen events exist', () => {
      const cards: ActivityCard[] = [createTestCard({ id: 'card-1' })];
      const timeline = createTimelineWithCards(cards);
      const props = createViewProps({
        timeline,
        isAutoFollowPaused: true,
        unseenEventCount: 5,
      });

      render(() => <ActivityTimelineView {...props} />);

      const jumpButton = screen.getByTestId('jump-to-latest-button');
      expect(jumpButton.getAttribute('aria-label')).toBe('Jump to latest activity (5 new events)');
    });

    it('jump button aria-label singular for one event', () => {
      const cards: ActivityCard[] = [createTestCard({ id: 'card-1' })];
      const timeline = createTimelineWithCards(cards);
      const props = createViewProps({
        timeline,
        isAutoFollowPaused: true,
        unseenEventCount: 1,
      });

      render(() => <ActivityTimelineView {...props} />);

      const jumpButton = screen.getByTestId('jump-to-latest-button');
      expect(jumpButton.getAttribute('aria-label')).toBe('Jump to latest activity (1 new event)');
    });

    it('paused indicator has correct aria attributes', () => {
      const cards: ActivityCard[] = [createTestCard({ id: 'card-1' })];
      const timeline = createTimelineWithCards(cards);
      const props = createViewProps({
        timeline,
        isAutoFollowPaused: true,
      });

      render(() => <ActivityTimelineView {...props} />);

      const jump = screen.getByTestId('jump-to-latest-button');
      expect(jump.tagName).toBe('BUTTON');
      expect(jump.getAttribute('aria-label')).toBe('Jump to latest activity');
      // Opaque: the popup surface, never a translucent tint.
      expect(jump.classList.contains('popup-surface')).toBe(true);
    });

    it('jump button is small, in the bottom-right corner', () => {
      const cards: ActivityCard[] = [createTestCard({ id: 'card-1' })];
      const timeline = createTimelineWithCards(cards);
      const props = createViewProps({
        timeline,
        isAutoFollowPaused: true,
      });

      render(() => <ActivityTimelineView {...props} />);

      const jumpButton = screen.getByTestId('jump-to-latest-button');
      // Small and out of the reading column (operator, 2026-11-23).
      expect(jumpButton.classList.contains('absolute')).toBe(true);
      expect(jumpButton.classList.contains('bottom-3')).toBe(true);
      expect(jumpButton.classList.contains('right-3')).toBe(true);
      expect(jumpButton.classList.contains('h-8')).toBe(true);
    });

    it('neither paused indicator nor jump button shown when timeline is empty', () => {
      const timeline = new ActivityTimelineVM({});
      const props = createViewProps({
        timeline,
        isAutoFollowPaused: true,
      });

      render(() => <ActivityTimelineView {...props} />);

      expect(screen.queryByTestId('jump-to-latest-button')).toBeFalsy();
    });

    it('renders only the rows near the viewport of a hydrated long timeline', async () => {
      const originalRequestAnimationFrame = globalThis.requestAnimationFrame;
      const originalCancelAnimationFrame = globalThis.cancelAnimationFrame;
      globalThis.requestAnimationFrame = (callback: FrameRequestCallback): number => {
        callback(0);
        return 1;
      };
      globalThis.cancelAnimationFrame = vi.fn();

      try {
        const cards = Array.from({ length: 60 }, (_, index) =>
          createTestCard({
            id: `card-${index}`,
            type: 'thought',
            content: { text: `Hydrated event ${index}` },
          }),
        );
        const timeline = createTimelineWithCards(cards);
        const props = createViewProps({
          timeline,
          isAutoFollowPaused: false,
          virtualScrollThreshold: 10,
        });

        render(() => <ActivityTimelineView {...props} />);

        // The virtual list (createRowVirtualizer): a bounded window of the 60
        // rows, between two spacers.
        await waitFor(() => {
          const rendered = document.querySelectorAll('[role="article"]').length;
          expect(rendered).toBeGreaterThan(0);
          expect(rendered).toBeLessThan(60);
        });
      } finally {
        globalThis.requestAnimationFrame = originalRequestAnimationFrame;
        globalThis.cancelAnimationFrame = originalCancelAnimationFrame;
      }
    });
  });
});
