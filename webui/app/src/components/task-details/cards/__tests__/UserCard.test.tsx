/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * M0.6: UserCard Component Tests
 *
 * Comprehensive test suite for the UserCard component covering:
 * - Sender name display (via ActivityCard senderName)
 * - Optimistic state with spinner
 * - Confirmation state
 * - Copy functionality
 * - Dimmed styling
 * - Edit-to-branch button
 */

import { describe, it, expect, vi, afterEach } from 'vitest';
import { render, screen, cleanup, fireEvent } from '@solidjs/testing-library';

import { UserCard } from '../UserCard';

describe('M0.6: UserCard Component Tests', () => {
  afterEach(() => {
    cleanup();
  });

  describe('Basic Rendering', () => {
    it('renders user input content', () => {
      render(() => <UserCard content="Hello, world!" inputType="text" timestamp="10:30:00" />);

      const card = screen.getByTestId('activity-card');
      expect(card).toBeTruthy();

      const content = screen.getByTestId('user-content-text');
      expect(content.textContent).toBe('Hello, world!');
    });

    it('applies dimmed styling when isDimmed is true', () => {
      render(() => (
        <UserCard content="Test content" inputType="text" timestamp="10:30:00" isDimmed={true} />
      ));

      const card = screen.getByTestId('activity-card');
      expect(card.classList.contains('opacity-50')).toBe(true);
    });

    it('preserves whitespace in content', () => {
      render(() => (
        <UserCard content="Line 1\nLine 2\n  Indented" inputType="text" timestamp="10:30:00" />
      ));

      const content = screen.getByTestId('user-content-text');
      expect(content.classList.contains('whitespace-pre-wrap')).toBe(true);
    });
  });

  describe('Sender Name Display', () => {
    it('shows "You" as sender name when no userName provided', () => {
      render(() => <UserCard content="Test" inputType="text" timestamp="10:30:00" />);

      // The ActivityCard renders senderName in the header
      const card = screen.getByTestId('activity-card');
      const header = card.querySelector('header');
      expect(header?.textContent).toContain('You');
    });

    it('shows user name as sender name when userName provided', () => {
      render(() => (
        <UserCard content="Test" inputType="text" userName="John" timestamp="10:30:00" />
      ));

      const card = screen.getByTestId('activity-card');
      const header = card.querySelector('header');
      expect(header?.textContent).toContain('John');
    });

    it('shows custom user name in header', () => {
      render(() => (
        <UserCard content="Test" inputType="text" userName="Alice" timestamp="10:30:00" />
      ));

      const card = screen.getByTestId('activity-card');
      const header = card.querySelector('header');
      expect(header?.textContent).toContain('Alice');
    });
  });

  describe('Audio Indicator', () => {
    it('shows audio indicator for voice messages', () => {
      render(() => <UserCard content="Transcribed voice" inputType="audio" timestamp="10:30:00" />);

      const audioIndicator = screen.getByTestId('audio-indicator');
      expect(audioIndicator).toBeTruthy();
      expect(audioIndicator.textContent).toContain('Transcribed from audio');
    });

    it('does not show audio indicator for text messages', () => {
      render(() => <UserCard content="Text message" inputType="text" timestamp="10:30:00" />);

      expect(screen.queryByTestId('audio-indicator')).toBeFalsy();
    });
  });

  describe('Optimistic State (Not Confirmed)', () => {
    it('shows spinner when isConfirmed is false', () => {
      render(() => (
        <UserCard content="Sending..." inputType="text" isConfirmed={false} timestamp="10:30:00" />
      ));

      const spinner = screen.getByTestId('user-input-spinner');
      expect(spinner).toBeTruthy();
    });

    it('shows optimistic notice when isConfirmed is false', () => {
      render(() => (
        <UserCard content="Sending..." inputType="text" isConfirmed={false} timestamp="10:30:00" />
      ));

      const notice = screen.getByTestId('optimistic-notice');
      expect(notice).toBeTruthy();
      expect(notice.textContent).toContain('Sending to agent');
    });

    it('applies reduced opacity to content when not confirmed', () => {
      render(() => (
        <UserCard content="Sending..." inputType="text" isConfirmed={false} timestamp="10:30:00" />
      ));

      const contentBox = screen.getByTestId('user-content-box');
      expect(contentBox.classList.contains('opacity-70')).toBe(true);
    });

    it('spinner has loading role', () => {
      render(() => (
        <UserCard content="Sending..." inputType="text" isConfirmed={false} timestamp="10:30:00" />
      ));

      const spinner = screen.getByTestId('user-input-spinner');
      expect(spinner.getAttribute('role')).toBe('status');
    });
  });

  describe('Confirmed State', () => {
    it('does not show sent indicator when isConfirmed is true', () => {
      render(() => (
        <UserCard
          content="Confirmed message"
          inputType="text"
          isConfirmed={true}
          timestamp="10:30:00"
        />
      ));

      // Sent indicator removed — confirmed messages show no status
      const confirmed = screen.queryByTestId('user-input-confirmed');
      expect(confirmed).toBeFalsy();
    });

    it('does not show sent indicator when isConfirmed is undefined', () => {
      render(() => <UserCard content="Default state" inputType="text" timestamp="10:30:00" />);

      const confirmed = screen.queryByTestId('user-input-confirmed');
      expect(confirmed).toBeFalsy();
    });

    it('does not show spinner when confirmed', () => {
      render(() => (
        <UserCard content="Confirmed" inputType="text" isConfirmed={true} timestamp="10:30:00" />
      ));

      expect(screen.queryByTestId('user-input-spinner')).toBeFalsy();
    });

    it('does not show optimistic notice when confirmed', () => {
      render(() => (
        <UserCard content="Confirmed" inputType="text" isConfirmed={true} timestamp="10:30:00" />
      ));

      expect(screen.queryByTestId('optimistic-notice')).toBeFalsy();
    });

    it('does not apply reduced opacity when confirmed', () => {
      render(() => (
        <UserCard content="Confirmed" inputType="text" isConfirmed={true} timestamp="10:30:00" />
      ));

      const contentBox = screen.getByTestId('user-content-box');
      expect(contentBox.classList.contains('opacity-70')).toBe(false);
    });
  });

  describe('Copy Functionality', () => {
    it('copies content when copy button clicked', async () => {
      const writeText = vi.fn().mockResolvedValue(undefined);
      Object.assign(navigator, {
        clipboard: { writeText },
      });

      render(() => <UserCard content="Content to copy" inputType="text" timestamp="10:30:00" />);

      const copyButton = screen.getByTestId('card-copy-button');
      await fireEvent.click(copyButton);

      expect(writeText).toHaveBeenCalledWith('Content to copy');
    });
  });

  describe('Styling', () => {
    it('renders content text with proper classes', () => {
      render(() => <UserCard content="Test" inputType="text" timestamp="10:30:00" />);

      const content = screen.getByTestId('user-content-text');
      expect(content.classList.contains('text-sm')).toBe(true);
      expect(content.classList.contains('text-primary')).toBe(true);
    });

    it('applies user card type to activity card', () => {
      render(() => <UserCard content="Test" inputType="text" timestamp="10:30:00" />);

      const card = screen.getByTestId('activity-card');
      expect(card.getAttribute('data-card-type')).toBe('user');
    });
  });

  describe('Accessibility', () => {
    it('has proper card aria-label', () => {
      render(() => <UserCard content="Test" inputType="text" timestamp="10:30:00" />);

      const card = screen.getByTestId('activity-card');
      expect(card.getAttribute('aria-label')).toContain('user');
    });

    it('spinner has accessible label', () => {
      render(() => (
        <UserCard content="Test" inputType="text" isConfirmed={false} timestamp="10:30:00" />
      ));

      const spinner = screen.getByTestId('user-input-spinner');
      expect(spinner.getAttribute('aria-label')).toBe('Sending...');
    });

    it('labels copy and expand controls for long campaign prompts', async () => {
      const longPrompt = Array.from(
        { length: 22 },
        (_, index) => `Prompt line ${index + 1}: keep this campaign context inspectable.`,
      ).join('\n');

      render(() => <UserCard content={longPrompt} inputType="text" timestamp="10:30:00" />);

      expect(screen.getByTestId('card-copy-button').getAttribute('aria-label')).toBe(
        'Copy activity content',
      );

      const expandButton = screen.getByTestId('card-expand-button');
      expect(expandButton.getAttribute('aria-label')).toBe('Expand activity content');
      expect(expandButton.getAttribute('aria-expanded')).toBe('false');

      await fireEvent.click(expandButton);

      expect(expandButton.getAttribute('aria-label')).toBe('Collapse activity content');
      expect(expandButton.getAttribute('aria-expanded')).toBe('true');
    });
  });

  describe('Long Content', () => {
    it('handles long content with word break', () => {
      const longWord = 'a'.repeat(100);

      render(() => <UserCard content={longWord} inputType="text" timestamp="10:30:00" />);

      const content = screen.getByTestId('user-content-text');
      expect(content.classList.contains('break-words')).toBe(true);
    });

    it('handles multi-paragraph content', () => {
      render(() => (
        <UserCard
          content="Paragraph 1\n\nParagraph 2\n\nParagraph 3"
          inputType="text"
          timestamp="10:30:00"
        />
      ));

      const content = screen.getByTestId('user-content-text');
      expect(content.textContent).toContain('Paragraph 1');
      expect(content.textContent).toContain('Paragraph 2');
      expect(content.textContent).toContain('Paragraph 3');
    });

    it('collapses long campaign prompts until expanded', async () => {
      const longPrompt = Array.from(
        { length: 22 },
        (_, index) => `Prompt line ${index + 1}: keep this campaign context inspectable.`,
      ).join('\n');

      render(() => <UserCard content={longPrompt} inputType="text" timestamp="10:30:00" />);

      const body = screen.getByTestId('card-body');
      expect(body.className).toContain('max-h-40');
      expect(screen.getByTestId('user-content-long-summary').textContent).toContain('22 lines /');

      const content = screen.getByTestId('user-content-text');
      expect(content.textContent).toContain('Prompt line 1');
      expect(content.textContent).not.toContain('Prompt line 22');

      await fireEvent.click(screen.getByTestId('card-expand-button'));

      expect(body.className).not.toContain('max-h-40');
      expect(content.textContent).toContain('Prompt line 22');
    });
  });
});
