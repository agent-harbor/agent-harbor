/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * M0.6: UserCard Component Tests
 *
 * Comprehensive test suite for the UserCard component covering:
 * - Title generation (YOU WROTE / YOU SAID)
 * - Collaborative mode with user names
 * - Input type icons (text vs audio)
 * - Optimistic state with spinner
 * - Confirmation state
 * - Copy functionality
 * - Dimmed styling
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
      render(() => (
        <UserCard
          content="Hello, world!"
          inputType="text"
          timestamp="10:30:00"
        />
      ));

      const card = screen.getByTestId('activity-card');
      expect(card).toBeTruthy();

      const content = screen.getByTestId('user-content-text');
      expect(content.textContent).toBe('Hello, world!');
    });

    it('applies dimmed styling when isDimmed is true', () => {
      render(() => (
        <UserCard
          content="Test content"
          inputType="text"
          timestamp="10:30:00"
          isDimmed={true}
        />
      ));

      const card = screen.getByTestId('activity-card');
      expect(card.classList.contains('opacity-50')).toBe(true);
    });

    it('preserves whitespace in content', () => {
      render(() => (
        <UserCard
          content="Line 1\nLine 2\n  Indented"
          inputType="text"
          timestamp="10:30:00"
        />
      ));

      const content = screen.getByTestId('user-content-text');
      expect(content.classList.contains('whitespace-pre-wrap')).toBe(true);
    });
  });

  describe('Title Generation', () => {
    it('shows "YOU WROTE" for text input without user name', () => {
      render(() => (
        <UserCard
          content="Test"
          inputType="text"
          timestamp="10:30:00"
        />
      ));

      const title = screen.getByTestId('card-title');
      expect(title.textContent).toBe('YOU WROTE');
    });

    it('shows "YOU SAID" for audio input without user name', () => {
      render(() => (
        <UserCard
          content="Test"
          inputType="audio"
          timestamp="10:30:00"
        />
      ));

      const title = screen.getByTestId('card-title');
      expect(title.textContent).toBe('YOU SAID');
    });

    it('shows "JOHN WROTE" for text input with user name', () => {
      render(() => (
        <UserCard
          content="Test"
          inputType="text"
          userName="John"
          timestamp="10:30:00"
        />
      ));

      const title = screen.getByTestId('card-title');
      expect(title.textContent).toBe('JOHN WROTE');
    });

    it('shows "ALICE SAID" for audio input with user name', () => {
      render(() => (
        <UserCard
          content="Test"
          inputType="audio"
          userName="Alice"
          timestamp="10:30:00"
        />
      ));

      const title = screen.getByTestId('card-title');
      expect(title.textContent).toBe('ALICE SAID');
    });

    it('uppercases user name in title', () => {
      render(() => (
        <UserCard
          content="Test"
          inputType="text"
          userName="bob"
          timestamp="10:30:00"
        />
      ));

      const title = screen.getByTestId('card-title');
      expect(title.textContent).toBe('BOB WROTE');
    });
  });

  describe('Input Type Display', () => {
    it('shows "Text message" label for text input', () => {
      render(() => (
        <UserCard
          content="Test"
          inputType="text"
          timestamp="10:30:00"
        />
      ));

      const label = screen.getByTestId('input-type-label');
      expect(label.textContent).toBe('Text message');
    });

    it('shows "Voice message" label for audio input', () => {
      render(() => (
        <UserCard
          content="Test"
          inputType="audio"
          timestamp="10:30:00"
        />
      ));

      const label = screen.getByTestId('input-type-label');
      expect(label.textContent).toBe('Voice message');
    });

    it('shows input type icon', () => {
      render(() => (
        <UserCard
          content="Test"
          inputType="text"
          timestamp="10:30:00"
        />
      ));

      const iconContainer = screen.getByTestId('input-type-icon');
      expect(iconContainer).toBeTruthy();
      const icon = iconContainer.querySelector('svg');
      expect(icon).toBeTruthy();
    });

    it('shows audio indicator for voice messages', () => {
      render(() => (
        <UserCard
          content="Transcribed voice"
          inputType="audio"
          timestamp="10:30:00"
        />
      ));

      const audioIndicator = screen.getByTestId('audio-indicator');
      expect(audioIndicator).toBeTruthy();
      expect(audioIndicator.textContent).toContain('Transcribed from audio');
    });

    it('does not show audio indicator for text messages', () => {
      render(() => (
        <UserCard
          content="Text message"
          inputType="text"
          timestamp="10:30:00"
        />
      ));

      expect(screen.queryByTestId('audio-indicator')).toBeFalsy();
    });
  });

  describe('Collaborative Mode', () => {
    it('shows collaborative indicator with user name', () => {
      render(() => (
        <UserCard
          content="Test"
          inputType="text"
          userName="Sarah"
          timestamp="10:30:00"
        />
      ));

      const indicator = screen.getByTestId('collaborative-indicator');
      expect(indicator).toBeTruthy();
      expect(indicator.textContent).toContain('from Sarah');
    });

    it('does not show collaborative indicator without user name', () => {
      render(() => (
        <UserCard
          content="Test"
          inputType="text"
          timestamp="10:30:00"
        />
      ));

      expect(screen.queryByTestId('collaborative-indicator')).toBeFalsy();
    });
  });

  describe('User Avatar', () => {
    it('shows avatar with user initial when userName provided', () => {
      render(() => (
        <UserCard
          content="Test"
          inputType="text"
          userName="Michael"
          timestamp="10:30:00"
        />
      ));

      const avatar = screen.getByTestId('user-avatar');
      expect(avatar).toBeTruthy();
      expect(avatar.textContent).toBe('M');
    });

    it('shows avatar with ? when no userName', () => {
      render(() => (
        <UserCard
          content="Test"
          inputType="text"
          timestamp="10:30:00"
        />
      ));

      const avatar = screen.getByTestId('user-avatar');
      expect(avatar).toBeTruthy();
      expect(avatar.textContent).toBe('?');
    });

    it('capitalizes avatar initial', () => {
      render(() => (
        <UserCard
          content="Test"
          inputType="text"
          userName="lowercase"
          timestamp="10:30:00"
        />
      ));

      const avatar = screen.getByTestId('user-avatar');
      expect(avatar.textContent).toBe('L');
    });
  });

  describe('Optimistic State (Not Confirmed)', () => {
    it('shows spinner when isConfirmed is false', () => {
      render(() => (
        <UserCard
          content="Sending..."
          inputType="text"
          isConfirmed={false}
          timestamp="10:30:00"
        />
      ));

      const spinner = screen.getByTestId('user-input-spinner');
      expect(spinner).toBeTruthy();
    });

    it('shows optimistic notice when isConfirmed is false', () => {
      render(() => (
        <UserCard
          content="Sending..."
          inputType="text"
          isConfirmed={false}
          timestamp="10:30:00"
        />
      ));

      const notice = screen.getByTestId('optimistic-notice');
      expect(notice).toBeTruthy();
      expect(notice.textContent).toContain('Sending to agent');
    });

    it('applies reduced opacity to content when not confirmed', () => {
      render(() => (
        <UserCard
          content="Sending..."
          inputType="text"
          isConfirmed={false}
          timestamp="10:30:00"
        />
      ));

      const contentBox = screen.getByTestId('user-content-box');
      expect(contentBox.classList.contains('opacity-70')).toBe(true);
    });

    it('spinner has loading role', () => {
      render(() => (
        <UserCard
          content="Sending..."
          inputType="text"
          isConfirmed={false}
          timestamp="10:30:00"
        />
      ));

      const spinner = screen.getByTestId('user-input-spinner');
      expect(spinner.getAttribute('role')).toBe('status');
    });
  });

  describe('Confirmed State', () => {
    it('shows confirmed indicator when isConfirmed is true', () => {
      render(() => (
        <UserCard
          content="Confirmed message"
          inputType="text"
          isConfirmed={true}
          timestamp="10:30:00"
        />
      ));

      const confirmed = screen.getByTestId('user-input-confirmed');
      expect(confirmed).toBeTruthy();
      expect(confirmed.textContent).toContain('Sent');
    });

    it('shows confirmed indicator when isConfirmed is undefined', () => {
      render(() => (
        <UserCard
          content="Default state"
          inputType="text"
          timestamp="10:30:00"
        />
      ));

      const confirmed = screen.getByTestId('user-input-confirmed');
      expect(confirmed).toBeTruthy();
    });

    it('does not show spinner when confirmed', () => {
      render(() => (
        <UserCard
          content="Confirmed"
          inputType="text"
          isConfirmed={true}
          timestamp="10:30:00"
        />
      ));

      expect(screen.queryByTestId('user-input-spinner')).toBeFalsy();
    });

    it('does not show optimistic notice when confirmed', () => {
      render(() => (
        <UserCard
          content="Confirmed"
          inputType="text"
          isConfirmed={true}
          timestamp="10:30:00"
        />
      ));

      expect(screen.queryByTestId('optimistic-notice')).toBeFalsy();
    });

    it('does not apply reduced opacity when confirmed', () => {
      render(() => (
        <UserCard
          content="Confirmed"
          inputType="text"
          isConfirmed={true}
          timestamp="10:30:00"
        />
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

      render(() => (
        <UserCard
          content="Content to copy"
          inputType="text"
          timestamp="10:30:00"
        />
      ));

      const copyButton = screen.getByTestId('card-copy-button');
      await fireEvent.click(copyButton);

      expect(writeText).toHaveBeenCalledWith('Content to copy');
    });
  });

  describe('Styling', () => {
    it('applies orange color scheme for user content', () => {
      render(() => (
        <UserCard
          content="Test"
          inputType="text"
          timestamp="10:30:00"
        />
      ));

      const contentBox = screen.getByTestId('user-content-box');
      expect(contentBox.classList.contains('bg-orange-950/20')).toBe(true);
    });

    it('applies Agent Harbor design system colors', () => {
      render(() => (
        <UserCard
          content="Test"
          inputType="text"
          timestamp="10:30:00"
        />
      ));

      const card = screen.getByTestId('activity-card');
      expect(card.classList.contains('bg-gray-900')).toBe(true);
    });

    it('avatar has orange styling', () => {
      render(() => (
        <UserCard
          content="Test"
          inputType="text"
          timestamp="10:30:00"
        />
      ));

      const avatar = screen.getByTestId('user-avatar');
      expect(avatar.classList.contains('bg-orange-500/20')).toBe(true);
      expect(avatar.classList.contains('text-orange-400')).toBe(true);
    });
  });

  describe('Accessibility', () => {
    it('has proper card aria-label', () => {
      render(() => (
        <UserCard
          content="Test"
          inputType="text"
          timestamp="10:30:00"
        />
      ));

      const card = screen.getByTestId('activity-card');
      expect(card.getAttribute('aria-label')).toContain('user');
    });

    it('icons are hidden from screen readers', () => {
      render(() => (
        <UserCard
          content="Test"
          inputType="text"
          timestamp="10:30:00"
        />
      ));

      const iconContainer = screen.getByTestId('input-type-icon');
      expect(iconContainer.getAttribute('aria-hidden')).toBe('true');
    });

    it('spinner has accessible label', () => {
      render(() => (
        <UserCard
          content="Test"
          inputType="text"
          isConfirmed={false}
          timestamp="10:30:00"
        />
      ));

      const spinner = screen.getByTestId('user-input-spinner');
      expect(spinner.getAttribute('aria-label')).toBe('Sending...');
    });
  });

  describe('Long Content', () => {
    it('handles long content with word break', () => {
      const longWord = 'a'.repeat(100);

      render(() => (
        <UserCard
          content={longWord}
          inputType="text"
          timestamp="10:30:00"
        />
      ));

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
  });
});
