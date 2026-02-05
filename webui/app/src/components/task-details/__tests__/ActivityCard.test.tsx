/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * M0.6: ActivityCard Component Tests
 *
 * Comprehensive test suite for the ActivityCard component covering:
 * - Card type rendering (thought, ran, edited, read, deleted, user, completed)
 * - Header/body/control box structure
 * - Dimmed styling for forked events
 * - Copy and expand functionality
 * - Accessibility attributes
 */

import { describe, it, expect, vi, afterEach } from 'vitest';
import { render, screen, cleanup, fireEvent } from '@solidjs/testing-library';

import { ActivityCard, type ActivityCardTypeLabel } from '../ActivityCard';

describe('M0.6: ActivityCard Component Tests', () => {
  afterEach(() => {
    cleanup();
  });

  describe('Basic Rendering', () => {
    it('renders card with correct structure', () => {
      render(() => (
        <ActivityCard
          type="thought"
          title="Test Title"
          timestamp="10:30:00"
        >
          <div>Test content</div>
        </ActivityCard>
      ));

      // Should render card container
      const card = screen.getByTestId('activity-card');
      expect(card).toBeTruthy();

      // Should render title box
      const titleBox = screen.getByTestId('card-title-box');
      expect(titleBox).toBeTruthy();
      expect(titleBox.textContent).toContain('thought');

      // Should render control box
      const controlBox = screen.getByTestId('card-control-box');
      expect(controlBox).toBeTruthy();

      // Should render timestamp
      const timestamp = screen.getByTestId('card-timestamp');
      expect(timestamp).toBeTruthy();
      expect(timestamp.textContent).toBe('10:30:00');

      // Should render title
      const title = screen.getByTestId('card-title');
      expect(title).toBeTruthy();
      expect(title.textContent).toBe('Test Title');

      // Should render body with children
      const body = screen.getByTestId('card-body');
      expect(body).toBeTruthy();
      expect(body.textContent).toContain('Test content');
    });

    it('renders all card types with correct icons', () => {
      const cardTypes: Array<{ type: ActivityCardTypeLabel; icon: string }> = [
        { type: 'thought', icon: '💭' },
        { type: 'ran', icon: '▶' },
        { type: 'edited', icon: '✏️' },
        { type: 'read', icon: '📖' },
        { type: 'deleted', icon: '🗑️' },
        { type: 'plan', icon: '📋' },
        { type: 'user', icon: '👤' },
        { type: 'completed', icon: '✅' },
      ];

      cardTypes.forEach(({ type, icon }) => {
        render(() => (
          <ActivityCard
            type={type}
            title={`${type} title`}
            timestamp="10:00:00"
          >
            <div>Content</div>
          </ActivityCard>
        ));

        const titleBox = screen.getByTestId('card-title-box');
        expect(titleBox.textContent).toContain(icon);
        expect(titleBox.textContent).toContain(type);

        // Check data attribute
        const card = screen.getByTestId('activity-card');
        expect(card.getAttribute('data-card-type')).toBe(type);

        cleanup();
      });
    });
  });

  describe('Dimmed Styling', () => {
    it('applies dimmed styling when isDimmed is true', () => {
      render(() => (
        <ActivityCard
          type="thought"
          title="Dimmed Card"
          timestamp="10:00:00"
          isDimmed={true}
        >
          <div>Content</div>
        </ActivityCard>
      ));

      const card = screen.getByTestId('activity-card');
      expect(card.classList.contains('opacity-50')).toBe(true);

      // Should show dimmed indicator
      const indicator = screen.getByTestId('dimmed-indicator');
      expect(indicator).toBeTruthy();
      expect(indicator.textContent).toContain('Forked');
    });

    it('does not apply dimmed styling when isDimmed is false', () => {
      render(() => (
        <ActivityCard
          type="thought"
          title="Normal Card"
          timestamp="10:00:00"
          isDimmed={false}
        >
          <div>Content</div>
        </ActivityCard>
      ));

      const card = screen.getByTestId('activity-card');
      expect(card.classList.contains('opacity-50')).toBe(false);

      // Should not show dimmed indicator
      const indicator = screen.queryByTestId('dimmed-indicator');
      expect(indicator).toBeFalsy();
    });
  });

  describe('Copy Functionality', () => {
    it('shows copy button when onCopy is provided', () => {
      const onCopy = vi.fn();

      render(() => (
        <ActivityCard
          type="thought"
          title="Copyable Card"
          timestamp="10:00:00"
          onCopy={onCopy}
        >
          <div>Content</div>
        </ActivityCard>
      ));

      const copyButton = screen.getByTestId('card-copy-button');
      expect(copyButton).toBeTruthy();
    });

    it('does not show copy button when onCopy is not provided', () => {
      render(() => (
        <ActivityCard
          type="thought"
          title="Non-copyable Card"
          timestamp="10:00:00"
        >
          <div>Content</div>
        </ActivityCard>
      ));

      const copyButton = screen.queryByTestId('card-copy-button');
      expect(copyButton).toBeFalsy();
    });

    it('calls onCopy when copy button is clicked', async () => {
      const onCopy = vi.fn();

      render(() => (
        <ActivityCard
          type="thought"
          title="Copyable Card"
          timestamp="10:00:00"
          onCopy={onCopy}
        >
          <div>Content</div>
        </ActivityCard>
      ));

      const copyButton = screen.getByTestId('card-copy-button');
      await fireEvent.click(copyButton);

      expect(onCopy).toHaveBeenCalledTimes(1);
    });

    it('shows copied feedback after clicking copy', async () => {
      const onCopy = vi.fn();

      render(() => (
        <ActivityCard
          type="thought"
          title="Copyable Card"
          timestamp="10:00:00"
          onCopy={onCopy}
        >
          <div>Content</div>
        </ActivityCard>
      ));

      const copyButton = screen.getByTestId('card-copy-button');

      // Before click: should say "Copy content"
      expect(copyButton.getAttribute('title')).toBe('Copy content');

      await fireEvent.click(copyButton);

      // After click: should say "Copied!"
      expect(copyButton.getAttribute('title')).toBe('Copied!');
    });
  });

  describe('Expand Functionality', () => {
    it('shows expand button when onExpand is provided', () => {
      const onExpand = vi.fn();

      render(() => (
        <ActivityCard
          type="thought"
          title="Expandable Card"
          timestamp="10:00:00"
          onExpand={onExpand}
        >
          <div>Content</div>
        </ActivityCard>
      ));

      const expandButton = screen.getByTestId('card-expand-button');
      expect(expandButton).toBeTruthy();
    });

    it('does not show expand button when onExpand is not provided', () => {
      render(() => (
        <ActivityCard
          type="thought"
          title="Non-expandable Card"
          timestamp="10:00:00"
        >
          <div>Content</div>
        </ActivityCard>
      ));

      const expandButton = screen.queryByTestId('card-expand-button');
      expect(expandButton).toBeFalsy();
    });

    it('toggles expand state when button is clicked', async () => {
      const onExpand = vi.fn();

      render(() => (
        <ActivityCard
          type="thought"
          title="Expandable Card"
          timestamp="10:00:00"
          onExpand={onExpand}
        >
          <div>Content</div>
        </ActivityCard>
      ));

      const expandButton = screen.getByTestId('card-expand-button');

      // Initial state: collapsed
      expect(expandButton.getAttribute('aria-expanded')).toBe('false');
      expect(expandButton.getAttribute('title')).toBe('Expand');

      // Click to expand
      await fireEvent.click(expandButton);

      expect(expandButton.getAttribute('aria-expanded')).toBe('true');
      expect(expandButton.getAttribute('title')).toBe('Collapse');
      expect(onExpand).toHaveBeenCalledTimes(1);

      // Click to collapse
      await fireEvent.click(expandButton);

      expect(expandButton.getAttribute('aria-expanded')).toBe('false');
      expect(expandButton.getAttribute('title')).toBe('Expand');
    });

    it('limits body height when not expanded', () => {
      const onExpand = vi.fn();

      render(() => (
        <ActivityCard
          type="thought"
          title="Expandable Card"
          timestamp="10:00:00"
          onExpand={onExpand}
        >
          <div>Long content</div>
        </ActivityCard>
      ));

      const body = screen.getByTestId('card-body');

      // Should have max-height when not expanded
      expect(body.classList.contains('max-h-48')).toBe(true);
      expect(body.classList.contains('overflow-hidden')).toBe(true);
    });
  });

  describe('Accessibility', () => {
    it('has proper ARIA attributes', () => {
      render(() => (
        <ActivityCard
          type="thought"
          title="Accessible Card"
          timestamp="10:00:00"
        >
          <div>Content</div>
        </ActivityCard>
      ));

      const card = screen.getByTestId('activity-card');

      // Should be an article element
      expect(card.tagName).toBe('ARTICLE');

      // Should have aria-label
      expect(card.getAttribute('aria-label')).toContain('thought');
      expect(card.getAttribute('aria-label')).toContain('Accessible Card');
    });

    it('copy button has proper aria-label', () => {
      render(() => (
        <ActivityCard
          type="thought"
          title="Card"
          timestamp="10:00:00"
          onCopy={() => {}}
        >
          <div>Content</div>
        </ActivityCard>
      ));

      const copyButton = screen.getByTestId('card-copy-button');
      expect(copyButton.getAttribute('aria-label')).toBe('Copy content');
    });

    it('expand button has proper aria attributes', () => {
      render(() => (
        <ActivityCard
          type="thought"
          title="Card"
          timestamp="10:00:00"
          onExpand={() => {}}
        >
          <div>Content</div>
        </ActivityCard>
      ));

      const expandButton = screen.getByTestId('card-expand-button');
      expect(expandButton.getAttribute('aria-label')).toBe('Expand card');
      expect(expandButton.getAttribute('aria-expanded')).toBe('false');
    });
  });

  describe('Styling', () => {
    it('applies Agent Harbor design system colors', () => {
      render(() => (
        <ActivityCard
          type="thought"
          title="Styled Card"
          timestamp="10:00:00"
        >
          <div>Content</div>
        </ActivityCard>
      ));

      const card = screen.getByTestId('activity-card');

      // Should have dark theme styling
      expect(card.classList.contains('bg-gray-900')).toBe(true);
      expect(card.classList.contains('border')).toBe(true);
      expect(card.classList.contains('border-gray-800')).toBe(true);
      expect(card.classList.contains('rounded-lg')).toBe(true);
    });

    it('applies type-specific accent colors to title box', () => {
      const typeColors: Record<ActivityCardTypeLabel, string> = {
        thought: 'text-purple-400',
        ran: 'text-cyan-400',
        edited: 'text-green-400',
        read: 'text-blue-400',
        deleted: 'text-red-400',
        plan: 'text-yellow-400',
        user: 'text-orange-400',
        completed: 'text-emerald-400',
      };

      Object.entries(typeColors).forEach(([type, expectedColor]) => {
        render(() => (
          <ActivityCard
            type={type as ActivityCardTypeLabel}
            title={`${type} Card`}
            timestamp="10:00:00"
          >
            <div>Content</div>
          </ActivityCard>
        ));

        const titleBox = screen.getByTestId('card-title-box');
        expect(titleBox.classList.contains(expectedColor)).toBe(true);

        cleanup();
      });
    });
  });

  describe('Event Propagation', () => {
    it('stops propagation on copy button click', async () => {
      const onCopy = vi.fn();
      const onCardClick = vi.fn();

      render(() => (
        <div onClick={onCardClick}>
          <ActivityCard
            type="thought"
            title="Card"
            timestamp="10:00:00"
            onCopy={onCopy}
          >
            <div>Content</div>
          </ActivityCard>
        </div>
      ));

      const copyButton = screen.getByTestId('card-copy-button');
      await fireEvent.click(copyButton);

      expect(onCopy).toHaveBeenCalledTimes(1);
      // Card click should not be triggered due to stopPropagation
      expect(onCardClick).toHaveBeenCalledTimes(0);
    });

    it('stops propagation on expand button click', async () => {
      const onExpand = vi.fn();
      const onCardClick = vi.fn();

      render(() => (
        <div onClick={onCardClick}>
          <ActivityCard
            type="thought"
            title="Card"
            timestamp="10:00:00"
            onExpand={onExpand}
          >
            <div>Content</div>
          </ActivityCard>
        </div>
      ));

      const expandButton = screen.getByTestId('card-expand-button');
      await fireEvent.click(expandButton);

      expect(onExpand).toHaveBeenCalledTimes(1);
      // Card click should not be triggered due to stopPropagation
      expect(onCardClick).toHaveBeenCalledTimes(0);
    });
  });
});
