/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * M14: Tooltip Component Tests
 *
 * Comprehensive test suite for the Tooltip component covering:
 * - Basic rendering and visibility
 * - Hover behavior
 * - Position calculation
 * - Accessibility attributes
 * - Delay behavior
 */

import { describe, it, expect, afterEach, vi } from 'vitest';
import { render, screen, cleanup, fireEvent, waitFor } from '@solidjs/testing-library';

import { Tooltip } from '@agent-harbor/webui-shared/components/common/Tooltip/Tooltip';

describe('M14: Tooltip Component Tests', () => {
  afterEach(() => {
    cleanup();
  });

  describe('Basic Rendering', () => {
    it('renders children content', () => {
      render(() => (
        <Tooltip content="Tooltip text">
          <button>Hover me</button>
        </Tooltip>
      ));

      const trigger = screen.getByTestId('tooltip-trigger');
      expect(trigger).toBeTruthy();
      expect(trigger.textContent).toContain('Hover me');
    });

    it('does not show tooltip by default', () => {
      render(() => (
        <Tooltip content="Tooltip text">
          <button>Hover me</button>
        </Tooltip>
      ));

      const tooltip = screen.queryByTestId('tooltip-popup');
      expect(tooltip).toBeFalsy();
    });

    it('renders tooltip content when visible', async () => {
      render(() => (
        <Tooltip content="Tooltip text" delay={0}>
          <button>Hover me</button>
        </Tooltip>
      ));

      const trigger = screen.getByTestId('tooltip-trigger');
      await fireEvent.mouseEnter(trigger);

      await waitFor(() => {
        const tooltip = screen.getByTestId('tooltip-popup');
        expect(tooltip).toBeTruthy();
        expect(tooltip.textContent).toContain('Tooltip text');
      });
    });
  });

  describe('Hover Behavior', () => {
    it('shows tooltip on mouse enter after delay', async () => {
      vi.useFakeTimers();

      render(() => (
        <Tooltip content="Tooltip text" delay={200}>
          <button>Hover me</button>
        </Tooltip>
      ));

      const trigger = screen.getByTestId('tooltip-trigger');
      await fireEvent.mouseEnter(trigger);

      // Tooltip should not be visible yet
      expect(screen.queryByTestId('tooltip-popup')).toBeFalsy();

      // Advance timers past delay
      vi.advanceTimersByTime(250);

      await waitFor(() => {
        expect(screen.getByTestId('tooltip-popup')).toBeTruthy();
      });

      vi.useRealTimers();
    });

    it('hides tooltip on mouse leave', async () => {
      render(() => (
        <Tooltip content="Tooltip text" delay={0}>
          <button>Hover me</button>
        </Tooltip>
      ));

      const trigger = screen.getByTestId('tooltip-trigger');
      await fireEvent.mouseEnter(trigger);

      await waitFor(() => {
        expect(screen.getByTestId('tooltip-popup')).toBeTruthy();
      });

      await fireEvent.mouseLeave(trigger);

      await waitFor(() => {
        expect(screen.queryByTestId('tooltip-popup')).toBeFalsy();
      });
    });
  });

  describe('Disabled State', () => {
    it('does not show tooltip when disabled', async () => {
      render(() => (
        <Tooltip content="Tooltip text" disabled delay={0}>
          <button>Hover me</button>
        </Tooltip>
      ));

      const trigger = screen.getByTestId('tooltip-trigger');
      await fireEvent.mouseEnter(trigger);

      // Wait a bit to ensure tooltip would have appeared if not disabled
      await new Promise(resolve => setTimeout(resolve, 100));

      expect(screen.queryByTestId('tooltip-popup')).toBeFalsy();
    });
  });

  describe('Position', () => {
    it('sets position data attribute on tooltip', async () => {
      render(() => (
        <Tooltip content="Tooltip text" position="bottom" delay={0}>
          <button>Hover me</button>
        </Tooltip>
      ));

      const trigger = screen.getByTestId('tooltip-trigger');
      await fireEvent.mouseEnter(trigger);

      await waitFor(() => {
        const tooltip = screen.getByTestId('tooltip-popup');
        // The tooltip calculates position, might be different from preferred
        // but data-position should be set
        expect(tooltip.getAttribute('data-position')).toBeTruthy();
      });
    });
  });

  describe('Accessibility', () => {
    it('has role="tooltip" on popup', async () => {
      render(() => (
        <Tooltip content="Tooltip text" delay={0}>
          <button>Hover me</button>
        </Tooltip>
      ));

      const trigger = screen.getByTestId('tooltip-trigger');
      await fireEvent.mouseEnter(trigger);

      await waitFor(() => {
        const tooltip = screen.getByTestId('tooltip-popup');
        expect(tooltip.getAttribute('role')).toBe('tooltip');
      });
    });

    it('associates trigger with tooltip via aria-describedby', async () => {
      render(() => (
        <Tooltip content="Tooltip text" delay={0}>
          <button>Hover me</button>
        </Tooltip>
      ));

      const trigger = screen.getByTestId('tooltip-trigger');
      await fireEvent.mouseEnter(trigger);

      await waitFor(() => {
        const tooltip = screen.getByTestId('tooltip-popup');
        const tooltipId = tooltip.getAttribute('id');
        const triggerChild = trigger.querySelector('[aria-describedby]');
        expect(triggerChild?.getAttribute('aria-describedby')).toBe(tooltipId);
      });
    });

    it('shows tooltip on focus', async () => {
      render(() => (
        <Tooltip content="Tooltip text" delay={0}>
          <button>Hover me</button>
        </Tooltip>
      ));

      // Focus lands on the trigger's child; focusin bubbles to the trigger.
      screen.getByRole('button').focus();

      await waitFor(() => {
        expect(screen.getByTestId('tooltip-popup')).toBeTruthy();
      });
    });

    it('hides tooltip on blur', async () => {
      render(() => (
        <Tooltip content="Tooltip text" delay={0}>
          <button>Hover me</button>
        </Tooltip>
      ));

      // Focus lands on the trigger's child; focusin bubbles to the trigger.
      screen.getByRole('button').focus();

      await waitFor(() => {
        expect(screen.getByTestId('tooltip-popup')).toBeTruthy();
      });

      screen.getByRole('button').blur();

      await waitFor(() => {
        expect(screen.queryByTestId('tooltip-popup')).toBeFalsy();
      });
    });
  });

  describe('Custom Content', () => {
    it('renders JSX content', async () => {
      render(() => (
        <Tooltip
          content={
            <div data-testid="custom-content">
              <strong>Bold</strong> text
            </div>
          }
          delay={0}
        >
          <button>Hover me</button>
        </Tooltip>
      ));

      const trigger = screen.getByTestId('tooltip-trigger');
      await fireEvent.mouseEnter(trigger);

      await waitFor(() => {
        const customContent = screen.getByTestId('custom-content');
        expect(customContent).toBeTruthy();
        expect(customContent.querySelector('strong')).toBeTruthy();
      });
    });
  });

  describe('Max Width', () => {
    it('applies custom max width', async () => {
      render(() => (
        <Tooltip content="Tooltip text" maxWidth="150px" delay={0}>
          <button>Hover me</button>
        </Tooltip>
      ));

      const trigger = screen.getByTestId('tooltip-trigger');
      await fireEvent.mouseEnter(trigger);

      await waitFor(() => {
        const tooltip = screen.getByTestId('tooltip-popup');
        expect(tooltip.style.maxWidth).toBe('150px');
      });
    });
  });
});
