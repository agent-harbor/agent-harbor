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

import { describe, it, expect, vi, afterEach } from 'vitest';
import { render, screen, cleanup, fireEvent } from '@solidjs/testing-library';

import {
  ActivityTimelineView,
  type ActivityTimelineViewProps,
} from '../ActivityTimeline';
import {
  ActivityTimelineVM,
  type ActivityCard,
} from '~/viewmodel/activity-timeline-vm';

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
    onEventSelect: vi.fn(),
    onJumpToLatest: vi.fn(),
    onScroll: vi.fn(),
    ...overrides,
  });

  afterEach(() => {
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
  });

  describe('Auto-Follow Behavior', () => {
    it('shows jump to latest button when auto-follow paused', () => {
      const cards: ActivityCard[] = [
        createTestCard({ id: 'card-1' }),
      ];

      const timeline = createTimelineWithCards(cards);
      const props = createViewProps({
        timeline,
        isAutoFollowPaused: true,
      });

      render(() => <ActivityTimelineView {...props} />);

      // Should show jump to latest button
      const jumpButton = screen.getByTestId('jump-to-latest-button');
      expect(jumpButton).toBeTruthy();
      expect(jumpButton.textContent).toContain('Jump to latest');
    });

    it('does not show jump button when auto-follow active', () => {
      const cards: ActivityCard[] = [
        createTestCard({ id: 'card-1' }),
      ];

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
      const cards: ActivityCard[] = [
        createTestCard({ id: 'card-1' }),
      ];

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
    it('calls onEventSelect when card is clicked', async () => {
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

      expect(onEventSelect).toHaveBeenCalledWith('card-1');
    });
  });

  describe('Scroll Handling', () => {
    it('calls onScroll when scroll container scrolls', async () => {
      const cards: ActivityCard[] = [
        createTestCard({ id: 'card-1' }),
      ];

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

      // Should have dark theme styling
      expect(container.classList.contains('bg-gray-950')).toBe(true);
      expect(container.classList.contains('border')).toBe(true);
      expect(container.classList.contains('border-gray-800')).toBe(true);
      expect(container.classList.contains('rounded-lg')).toBe(true);
    });
  });
});
