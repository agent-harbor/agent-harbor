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

import {
  ActivityCard,
  type ActivityCardTypeLabel,
} from '@agent-harbor/webui-shared/components/task-details/ActivityCard';

describe('M0.6: ActivityCard Component Tests', () => {
  afterEach(() => {
    cleanup();
  });

  describe('Basic Rendering', () => {
    it('renders card with correct structure', () => {
      render(() => (
        <ActivityCard type="thought" title="Test Title" timestamp="10:30:00">
          <div>Test content</div>
        </ActivityCard>
      ));

      // Should render card container
      const card = screen.getByTestId('activity-card');
      expect(card).toBeTruthy();

      // Should render control box (visible on hover)
      const controlBox = screen.getByTestId('card-control-box');
      expect(controlBox).toBeTruthy();

      // Should render timestamp
      const timestamp = screen.getByTestId('card-timestamp');
      expect(timestamp).toBeTruthy();
      expect(timestamp.textContent).toBe('10:30:00');

      // Should render title in the fallback header (no senderName provided)
      const title = screen.getByTestId('card-title');
      expect(title).toBeTruthy();
      expect(title.textContent).toBe('Test Title');

      // Should render body with children
      const body = screen.getByTestId('card-body');
      expect(body).toBeTruthy();
      expect(body.textContent).toContain('Test content');
    });

    it('renders all card types with a line icon and a sentence-case label', () => {
      const cardTypes: Array<{ type: ActivityCardTypeLabel; label: string }> = [
        { type: 'thought', label: 'Thought' },
        { type: 'ran', label: 'Command' },
        { type: 'edited', label: 'Edit' },
        { type: 'read', label: 'Read' },
        { type: 'deleted', label: 'Deleted' },
        { type: 'plan', label: 'Plan' },
        { type: 'user', label: 'Message' },
        { type: 'completed', label: 'Completed' },
        { type: 'agent-question', label: 'Question' },
        { type: 'sub-agent', label: 'Sub-agent' },
      ];

      cardTypes.forEach(({ type, label }) => {
        render(() => (
          <ActivityCard type={type} title={`${type} title`} timestamp="10:00:00">
            <div>Content</div>
          </ActivityCard>
        ));

        // The header should contain the icon and type label (in fallback rendering without senderName)
        const card = screen.getByTestId('activity-card');
        const header = card.querySelector('header');
        expect(header?.querySelector(`svg[data-card-icon="${type}"]`)).toBeTruthy();
        expect(screen.getByTestId('card-kind').textContent).toBe(label);
        // No emoji kind icons: the header text is the label and the title only.
        expect(header?.textContent).not.toMatch(/\p{Extended_Pictographic}/u);

        // Check data attribute
        expect(card.getAttribute('data-card-type')).toBe(type);

        cleanup();
      });
    });
  });

  describe('Dimmed Styling', () => {
    it('applies dimmed styling when isDimmed is true', () => {
      render(() => (
        <ActivityCard type="thought" title="Dimmed Card" timestamp="10:00:00" isDimmed={true}>
          <div>Content</div>
        </ActivityCard>
      ));

      const card = screen.getByTestId('activity-card');
      // FEED-40: dimmed by its text colour and faded fills, never by an opacity on the card.
      expect(card.hasAttribute('data-dimmed')).toBe(true);
      expect(card.className).not.toMatch(/(^|\s)opacity-/);

      // Should show dimmed indicator
      const indicator = screen.getByTestId('dimmed-indicator');
      expect(indicator).toBeTruthy();
      expect(indicator.textContent).toContain('Forked');
      // In the header row after the title, not laid over the kind label.
      expect(card.querySelector('header')?.contains(indicator)).toBe(true);
    });

    it('does not apply dimmed styling when isDimmed is false', () => {
      render(() => (
        <ActivityCard type="thought" title="Normal Card" timestamp="10:00:00" isDimmed={false}>
          <div>Content</div>
        </ActivityCard>
      ));

      const card = screen.getByTestId('activity-card');
      expect(card.hasAttribute('data-dimmed')).toBe(false);

      // Should not show dimmed indicator
      const indicator = screen.queryByTestId('dimmed-indicator');
      expect(indicator).toBeFalsy();
    });

    it('names its frame in data-frame, which the dimmed sheet selects on', () => {
      const frameOf = (props: { senderName?: string; index?: number; frameless?: boolean }) => {
        render(() => (
          <ActivityCard type="thought" title="Card" timestamp="10:00:00" {...props}>
            <div>Content</div>
          </ActivityCard>
        ));
        const card = screen.getByTestId('activity-card');
        const found = [card.getAttribute('data-frame'), card.className.replace(/\s+/g, ' ')];
        cleanup();
        return found;
      };
      // A speaker's even row is tinted; the tint's class and its name go together.
      const [tint, tintClass] = frameOf({ senderName: 'Agent', index: 0 });
      expect(tint).toBe('tint');
      expect(tintClass).toMatch(/(^|\s)bg-surface-hover\/20(\s|$)/);
      expect(frameOf({ senderName: 'Agent', index: 1 })[0]).toBeNull();
      // A kind card is a framed box; a frameless one has no frame.
      const [box, boxClass] = frameOf({});
      expect(box).toBe('box');
      expect(boxClass).toMatch(/(^|\s)border-bdr-interactive(\s|$)/);
      expect(frameOf({ frameless: true })[0]).toBeNull();
    });
  });

  describe('Copy Functionality', () => {
    it('shows copy button when onCopy is provided', () => {
      const onCopy = vi.fn();

      render(() => (
        <ActivityCard type="thought" title="Copyable Card" timestamp="10:00:00" onCopy={onCopy}>
          <div>Content</div>
        </ActivityCard>
      ));

      const copyButton = screen.getByTestId('card-copy-button');
      expect(copyButton).toBeTruthy();
    });

    it('does not show copy button when onCopy is not provided', () => {
      render(() => (
        <ActivityCard type="thought" title="Non-copyable Card" timestamp="10:00:00">
          <div>Content</div>
        </ActivityCard>
      ));

      const copyButton = screen.queryByTestId('card-copy-button');
      expect(copyButton).toBeFalsy();
    });

    it('calls onCopy when copy button is clicked', async () => {
      const onCopy = vi.fn();

      render(() => (
        <ActivityCard type="thought" title="Copyable Card" timestamp="10:00:00" onCopy={onCopy}>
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
        <ActivityCard type="thought" title="Copyable Card" timestamp="10:00:00" onCopy={onCopy}>
          <div>Content</div>
        </ActivityCard>
      ));

      const copyButton = screen.getByTestId('card-copy-button');

      // Before click: should say "Copy"
      expect(copyButton.getAttribute('title')).toBe('Copy');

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
        <ActivityCard type="thought" title="Non-expandable Card" timestamp="10:00:00">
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
      expect(body.classList.contains('max-h-96')).toBe(true);
      expect(body.classList.contains('overflow-hidden')).toBe(true);
    });
  });

  describe('Accessibility', () => {
    it('has proper ARIA attributes', () => {
      render(() => (
        <ActivityCard type="thought" title="Accessible Card" timestamp="10:00:00">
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

    it('copy button has proper title', () => {
      render(() => (
        <ActivityCard type="thought" title="Card" timestamp="10:00:00" onCopy={() => {}}>
          <div>Content</div>
        </ActivityCard>
      ));

      const copyButton = screen.getByTestId('card-copy-button');
      expect(copyButton.getAttribute('title')).toBe('Copy');
    });

    it('expand button has proper aria attributes', () => {
      render(() => (
        <ActivityCard type="thought" title="Card" timestamp="10:00:00" onExpand={() => {}}>
          <div>Content</div>
        </ActivityCard>
      ));

      const expandButton = screen.getByTestId('card-expand-button');
      expect(expandButton.getAttribute('title')).toBe('Expand');
      expect(expandButton.getAttribute('aria-expanded')).toBe('false');
    });
  });

  describe('Styling', () => {
    it('applies Agent Harbor design system colors', () => {
      render(() => (
        <ActivityCard type="thought" title="Styled Card" timestamp="10:00:00">
          <div>Content</div>
        </ActivityCard>
      ));

      const card = screen.getByTestId('activity-card');

      // Should be a group article with transition
      expect(card.tagName).toBe('ARTICLE');
      expect(card.classList.contains('group/card')).toBe(true);
      expect(card.classList.contains('relative')).toBe(true);
    });

    it('applies type-specific accent colors to header label', () => {
      const typeColors: Record<ActivityCardTypeLabel, string> = {
        thought: 'text-[var(--lane-7)]',
        ran: 'text-[var(--lane-1)]',
        edited: 'text-[var(--lane-4)]',
        read: 'text-[var(--lane-5)]',
        deleted: 'text-status-error-text',
        plan: 'text-[var(--lane-3)]',
        user: 'text-[var(--lane-8)]',
        completed: 'text-status-success-text',
        feedback: 'text-[var(--lane-9)]',
        'agent-question': 'text-question-fg',
        'sub-agent': 'text-[var(--lane-10)]',
        delegation: 'text-[var(--lane-9)]',
        orchestration: 'text-[var(--lane-3)]',
        'llm-request': 'text-[var(--lane-11)]',
        started: 'text-brand',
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

        // The accent color is applied to the type label span in the header (fallback path)
        const card = screen.getByTestId('activity-card');
        const header = card.querySelector('header');
        const coloredSpan = header?.querySelector(`.${expectedColor.replace(/[[\]()/]/g, '\\$&')}`);
        expect(coloredSpan).toBeTruthy();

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
          <ActivityCard type="thought" title="Card" timestamp="10:00:00" onCopy={onCopy}>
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
          <ActivityCard type="thought" title="Card" timestamp="10:00:00" onExpand={onExpand}>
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
