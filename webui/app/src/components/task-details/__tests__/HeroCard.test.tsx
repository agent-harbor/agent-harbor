/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * M0.6: HeroCard Component Tests
 *
 * Comprehensive test suite for the HeroCard component covering:
 * - Elapsed time formatting and display
 * - Running vs completed state styling
 * - Stop button functionality
 * - Docked state and undock button
 * - Accessibility attributes
 */

import { describe, it, expect, vi, afterEach } from 'vitest';
import { render, screen, cleanup, fireEvent } from '@solidjs/testing-library';

import { HeroCard, formatElapsedTime } from '../HeroCard';

describe('M0.6: HeroCard Component Tests', () => {
  afterEach(() => {
    cleanup();
  });

  describe('formatElapsedTime Helper', () => {
    it('formats zero milliseconds as 00:00', () => {
      expect(formatElapsedTime(0)).toBe('00:00');
    });

    it('formats seconds correctly', () => {
      expect(formatElapsedTime(5000)).toBe('00:05');
      expect(formatElapsedTime(30000)).toBe('00:30');
      expect(formatElapsedTime(59000)).toBe('00:59');
    });

    it('formats minutes correctly', () => {
      expect(formatElapsedTime(60000)).toBe('01:00');
      expect(formatElapsedTime(90000)).toBe('01:30');
      expect(formatElapsedTime(300000)).toBe('05:00');
    });

    it('formats minutes and seconds together', () => {
      expect(formatElapsedTime(83000)).toBe('01:23');
      expect(formatElapsedTime(3599000)).toBe('59:59');
    });

    it('handles negative values as zero', () => {
      expect(formatElapsedTime(-1000)).toBe('00:00');
      expect(formatElapsedTime(-5000)).toBe('00:00');
    });

    it('handles large values', () => {
      expect(formatElapsedTime(3600000)).toBe('60:00'); // 1 hour
      expect(formatElapsedTime(7200000)).toBe('120:00'); // 2 hours
    });
  });

  describe('Basic Rendering', () => {
    it('renders hero card with children', () => {
      render(() => (
        <HeroCard elapsedMs={5000} isRunning={true}>
          <div data-testid="child-content">Test content</div>
        </HeroCard>
      ));

      const heroCard = screen.getByTestId('hero-card');
      expect(heroCard).toBeTruthy();

      const childContent = screen.getByTestId('child-content');
      expect(childContent).toBeTruthy();
      expect(childContent.textContent).toBe('Test content');
    });

    it('renders hero badge with elapsed time', () => {
      render(() => (
        <HeroCard elapsedMs={83000} isRunning={true}>
          <div>Content</div>
        </HeroCard>
      ));

      const badge = screen.getByTestId('hero-badge');
      expect(badge).toBeTruthy();

      const elapsedTime = screen.getByTestId('elapsed-time');
      expect(elapsedTime).toBeTruthy();
      expect(elapsedTime.textContent).toBe('01:23');
    });

    it('displays Active label when running', () => {
      render(() => (
        <HeroCard elapsedMs={5000} isRunning={true}>
          <div>Content</div>
        </HeroCard>
      ));

      const badge = screen.getByTestId('hero-badge');
      expect(badge.textContent).toContain('Active');
    });

    it('displays Completed label when not running', () => {
      render(() => (
        <HeroCard elapsedMs={5000} isRunning={false}>
          <div>Content</div>
        </HeroCard>
      ));

      const badge = screen.getByTestId('hero-badge');
      expect(badge.textContent).toContain('Completed');
    });
  });

  describe('Running State', () => {
    it('sets data-is-running attribute to true when running', () => {
      render(() => (
        <HeroCard elapsedMs={5000} isRunning={true}>
          <div>Content</div>
        </HeroCard>
      ));

      const heroCard = screen.getByTestId('hero-card');
      expect(heroCard.getAttribute('data-is-running')).toBe('true');
    });

    it('sets data-is-running attribute to false when not running', () => {
      render(() => (
        <HeroCard elapsedMs={5000} isRunning={false}>
          <div>Content</div>
        </HeroCard>
      ));

      const heroCard = screen.getByTestId('hero-card');
      expect(heroCard.getAttribute('data-is-running')).toBe('false');
    });

    it('shows animated status indicator when running', () => {
      render(() => (
        <HeroCard elapsedMs={5000} isRunning={true}>
          <div>Content</div>
        </HeroCard>
      ));

      const badge = screen.getByTestId('hero-badge');
      const indicator = badge.querySelector('span.animate-pulse');
      expect(indicator).toBeTruthy();
    });
  });

  describe('Stop Button', () => {
    it('shows stop button when running and onStop is provided', () => {
      const onStop = vi.fn();

      render(() => (
        <HeroCard elapsedMs={5000} isRunning={true} onStop={onStop}>
          <div>Content</div>
        </HeroCard>
      ));

      const stopButton = screen.getByTestId('hero-stop-button');
      expect(stopButton).toBeTruthy();
    });

    it('does not show stop button when not running', () => {
      const onStop = vi.fn();

      render(() => (
        <HeroCard elapsedMs={5000} isRunning={false} onStop={onStop}>
          <div>Content</div>
        </HeroCard>
      ));

      const stopButton = screen.queryByTestId('hero-stop-button');
      expect(stopButton).toBeFalsy();
    });

    it('does not show stop button when onStop is not provided', () => {
      render(() => (
        <HeroCard elapsedMs={5000} isRunning={true}>
          <div>Content</div>
        </HeroCard>
      ));

      const stopButton = screen.queryByTestId('hero-stop-button');
      expect(stopButton).toBeFalsy();
    });

    it('calls onStop when stop button is clicked', async () => {
      const onStop = vi.fn();

      render(() => (
        <HeroCard elapsedMs={5000} isRunning={true} onStop={onStop}>
          <div>Content</div>
        </HeroCard>
      ));

      const stopButton = screen.getByTestId('hero-stop-button');
      await fireEvent.click(stopButton);

      expect(onStop).toHaveBeenCalledTimes(1);
    });

    it('stops event propagation when stop button is clicked', async () => {
      const onStop = vi.fn();
      const onParentClick = vi.fn();

      render(() => (
        <div onClick={onParentClick}>
          <HeroCard elapsedMs={5000} isRunning={true} onStop={onStop}>
            <div>Content</div>
          </HeroCard>
        </div>
      ));

      const stopButton = screen.getByTestId('hero-stop-button');
      await fireEvent.click(stopButton);

      expect(onStop).toHaveBeenCalledTimes(1);
      expect(onParentClick).toHaveBeenCalledTimes(0);
    });
  });

  describe('Docked State', () => {
    it('sets data-is-docked attribute correctly', () => {
      render(() => (
        <HeroCard elapsedMs={5000} isRunning={true} isDocked={true}>
          <div>Content</div>
        </HeroCard>
      ));

      const heroCard = screen.getByTestId('hero-card');
      expect(heroCard.getAttribute('data-is-docked')).toBe('true');
    });

    it('applies docked positioning classes when docked', () => {
      render(() => (
        <HeroCard elapsedMs={5000} isRunning={true} isDocked={true}>
          <div>Content</div>
        </HeroCard>
      ));

      const heroCard = screen.getByTestId('hero-card');
      expect(heroCard.classList.contains('fixed')).toBe(true);
    });

    it('does not apply docked positioning when not docked', () => {
      render(() => (
        <HeroCard elapsedMs={5000} isRunning={true} isDocked={false}>
          <div>Content</div>
        </HeroCard>
      ));

      const heroCard = screen.getByTestId('hero-card');
      expect(heroCard.classList.contains('fixed')).toBe(false);
      expect(heroCard.classList.contains('relative')).toBe(true);
    });

    it('shows undock button when docked and onUndock is provided', () => {
      const onUndock = vi.fn();

      render(() => (
        <HeroCard elapsedMs={5000} isRunning={true} isDocked={true} onUndock={onUndock}>
          <div>Content</div>
        </HeroCard>
      ));

      const undockButton = screen.getByTestId('hero-undock-button');
      expect(undockButton).toBeTruthy();
    });

    it('does not show undock button when not docked', () => {
      const onUndock = vi.fn();

      render(() => (
        <HeroCard elapsedMs={5000} isRunning={true} isDocked={false} onUndock={onUndock}>
          <div>Content</div>
        </HeroCard>
      ));

      const undockButton = screen.queryByTestId('hero-undock-button');
      expect(undockButton).toBeFalsy();
    });

    it('calls onUndock when undock button is clicked', async () => {
      const onUndock = vi.fn();

      render(() => (
        <HeroCard elapsedMs={5000} isRunning={true} isDocked={true} onUndock={onUndock}>
          <div>Content</div>
        </HeroCard>
      ));

      const undockButton = screen.getByTestId('hero-undock-button');
      await fireEvent.click(undockButton);

      expect(onUndock).toHaveBeenCalledTimes(1);
    });
  });

  describe('Accessibility', () => {
    it('stop button has proper aria-label', () => {
      render(() => (
        <HeroCard elapsedMs={5000} isRunning={true} onStop={() => {}}>
          <div>Content</div>
        </HeroCard>
      ));

      const stopButton = screen.getByTestId('hero-stop-button');
      expect(stopButton.getAttribute('aria-label')).toBe('Stop running action');
    });

    it('undock button has proper aria-label', () => {
      render(() => (
        <HeroCard elapsedMs={5000} isRunning={true} isDocked={true} onUndock={() => {}}>
          <div>Content</div>
        </HeroCard>
      ));

      const undockButton = screen.getByTestId('hero-undock-button');
      expect(undockButton.getAttribute('aria-label')).toBe('Return to position in timeline');
    });
  });

  describe('Styling', () => {
    it('applies cyan accent styling', () => {
      render(() => (
        <HeroCard elapsedMs={5000} isRunning={true}>
          <div>Content</div>
        </HeroCard>
      ));

      const heroCard = screen.getByTestId('hero-card');
      const wrapper = heroCard.querySelector('div.ring-2') ?? heroCard.querySelector('div.ring-1');
      expect(wrapper).toBeTruthy();
    });

    it('applies stronger ring styling when running', () => {
      render(() => (
        <HeroCard elapsedMs={5000} isRunning={true}>
          <div>Content</div>
        </HeroCard>
      ));

      const heroCard = screen.getByTestId('hero-card');
      const wrapper = heroCard.querySelector('div.ring-2');
      expect(wrapper).toBeTruthy();
    });

    it('applies lighter ring styling when completed', () => {
      render(() => (
        <HeroCard elapsedMs={5000} isRunning={false}>
          <div>Content</div>
        </HeroCard>
      ));

      const heroCard = screen.getByTestId('hero-card');
      const wrapper = heroCard.querySelector('div.ring-1');
      expect(wrapper).toBeTruthy();
    });
  });

  describe('Elapsed Time Updates', () => {
    it('updates display when elapsedMs prop changes', () => {
      const { unmount } = render(() => (
        <HeroCard elapsedMs={5000} isRunning={true}>
          <div>Content</div>
        </HeroCard>
      ));

      let elapsedTime = screen.getByTestId('elapsed-time');
      expect(elapsedTime.textContent).toBe('00:05');

      unmount();

      render(() => (
        <HeroCard elapsedMs={65000} isRunning={true}>
          <div>Content</div>
        </HeroCard>
      ));

      elapsedTime = screen.getByTestId('elapsed-time');
      expect(elapsedTime.textContent).toBe('01:05');
    });
  });
});
