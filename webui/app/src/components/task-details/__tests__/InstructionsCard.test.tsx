/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * M0.6: InstructionsCard Component Tests
 *
 * Comprehensive test suite for the InstructionsCard component covering:
 * - Text input functionality
 * - Submission handling
 * - Action bar buttons (models, options, go/stop)
 * - Submission states
 * - Fork mode styling
 * - Context indicator
 * - Keyboard shortcuts
 */

import { describe, it, expect, vi, afterEach } from 'vitest';
import { render, screen, cleanup, fireEvent } from '@solidjs/testing-library';

import { InstructionsCard } from '../InstructionsCard';

describe('M0.6: InstructionsCard Component Tests', () => {
  afterEach(() => {
    cleanup();
  });

  describe('Basic Rendering', () => {
    it('renders instructions card with input', () => {
      render(() => (
        <InstructionsCard onSubmit={() => {}} />
      ));

      const card = screen.getByTestId('instructions-card');
      expect(card).toBeTruthy();

      const input = screen.getByTestId('instructions-input');
      expect(input).toBeTruthy();
    });

    it('renders with placeholder text', () => {
      render(() => (
        <InstructionsCard
          onSubmit={() => {}}
          placeholder="Custom placeholder"
        />
      ));

      const input = screen.getByTestId('instructions-input');
      expect(input.getAttribute('placeholder')).toBe('Custom placeholder');
    });

    it('renders with default placeholder when not provided', () => {
      render(() => (
        <InstructionsCard onSubmit={() => {}} />
      ));

      const input = screen.getByTestId('instructions-input');
      expect(input.getAttribute('placeholder')).toBe('Enter your instructions...');
    });

    it('renders with initial text', () => {
      render(() => (
        <InstructionsCard
          onSubmit={() => {}}
          initialText="Initial instructions"
        />
      ));

      const input = screen.getByTestId('instructions-input') as HTMLTextAreaElement;
      expect(input.value).toBe('Initial instructions');
    });
  });

  describe('Text Input', () => {
    it('updates text when user types', async () => {
      render(() => (
        <InstructionsCard onSubmit={() => {}} />
      ));

      const input = screen.getByTestId('instructions-input') as HTMLTextAreaElement;
      await fireEvent.input(input, { target: { value: 'New text' } });

      expect(input.value).toBe('New text');
    });

    it('disables input when disabled prop is true', () => {
      render(() => (
        <InstructionsCard onSubmit={() => {}} disabled={true} />
      ));

      const input = screen.getByTestId('instructions-input');
      expect(input.hasAttribute('disabled')).toBe(true);
    });

    it('disables input when submitting', () => {
      render(() => (
        <InstructionsCard onSubmit={() => {}} submissionState="submitting" />
      ));

      const input = screen.getByTestId('instructions-input');
      expect(input.hasAttribute('disabled')).toBe(true);
    });
  });

  describe('Action Bar', () => {
    it('renders models button', () => {
      render(() => (
        <InstructionsCard onSubmit={() => {}} />
      ));

      const modelsButton = screen.getByTestId('models-button');
      expect(modelsButton).toBeTruthy();
      expect(modelsButton.textContent).toContain('MODELS');
    });

    it('renders options button', () => {
      render(() => (
        <InstructionsCard onSubmit={() => {}} />
      ));

      const optionsButton = screen.getByTestId('options-button');
      expect(optionsButton).toBeTruthy();
    });

    it('renders submit button', () => {
      render(() => (
        <InstructionsCard onSubmit={() => {}} />
      ));

      const submitButton = screen.getByTestId('submit-button');
      expect(submitButton).toBeTruthy();
    });

    it('calls onModelsClick when models button clicked', async () => {
      const onModelsClick = vi.fn();

      render(() => (
        <InstructionsCard onSubmit={() => {}} onModelsClick={onModelsClick} />
      ));

      const modelsButton = screen.getByTestId('models-button');
      await fireEvent.click(modelsButton);

      expect(onModelsClick).toHaveBeenCalledTimes(1);
    });

    it('calls onOptionsClick when options button clicked', async () => {
      const onOptionsClick = vi.fn();

      render(() => (
        <InstructionsCard onSubmit={() => {}} onOptionsClick={onOptionsClick} />
      ));

      const optionsButton = screen.getByTestId('options-button');
      await fireEvent.click(optionsButton);

      expect(onOptionsClick).toHaveBeenCalledTimes(1);
    });
  });

  describe('Submit Button', () => {
    it('shows GO label in idle state', () => {
      render(() => (
        <InstructionsCard onSubmit={() => {}} initialText="Some text" />
      ));

      const submitButton = screen.getByTestId('submit-button');
      expect(submitButton.textContent).toContain('GO');
    });

    it('shows STOP label when processing', () => {
      render(() => (
        <InstructionsCard onSubmit={() => {}} isProcessing={true} />
      ));

      const submitButton = screen.getByTestId('submit-button');
      expect(submitButton.textContent).toContain('STOP');
    });

    it('shows Sending... label when submitting', () => {
      render(() => (
        <InstructionsCard onSubmit={() => {}} submissionState="submitting" />
      ));

      const submitButton = screen.getByTestId('submit-button');
      expect(submitButton.textContent).toContain('Sending');
    });

    it('shows Confirming... label when unconfirmed', () => {
      render(() => (
        <InstructionsCard onSubmit={() => {}} submissionState="unconfirmed" />
      ));

      const submitButton = screen.getByTestId('submit-button');
      expect(submitButton.textContent).toContain('Confirming');
    });

    it('disables submit button when text is empty', () => {
      render(() => (
        <InstructionsCard onSubmit={() => {}} />
      ));

      const submitButton = screen.getByTestId('submit-button');
      expect(submitButton.hasAttribute('disabled')).toBe(true);
    });

    it('enables submit button when text is not empty', async () => {
      render(() => (
        <InstructionsCard onSubmit={() => {}} />
      ));

      const input = screen.getByTestId('instructions-input');
      await fireEvent.input(input, { target: { value: 'Some text' } });

      const submitButton = screen.getByTestId('submit-button');
      expect(submitButton.hasAttribute('disabled')).toBe(false);
    });
  });

  describe('Submission Handling', () => {
    it('calls onSubmit with trimmed text when submit button clicked', async () => {
      const onSubmit = vi.fn();

      render(() => (
        <InstructionsCard onSubmit={onSubmit} />
      ));

      const input = screen.getByTestId('instructions-input');
      await fireEvent.input(input, { target: { value: '  My instructions  ' } });

      const submitButton = screen.getByTestId('submit-button');
      await fireEvent.click(submitButton);

      expect(onSubmit).toHaveBeenCalledWith('My instructions');
    });

    it('calls onStop when STOP is clicked during processing', async () => {
      const onStop = vi.fn();

      render(() => (
        <InstructionsCard onSubmit={() => {}} onStop={onStop} isProcessing={true} />
      ));

      const submitButton = screen.getByTestId('submit-button');
      await fireEvent.click(submitButton);

      expect(onStop).toHaveBeenCalledTimes(1);
    });

    it('does not call onSubmit when text is empty', async () => {
      const onSubmit = vi.fn();

      render(() => (
        <InstructionsCard onSubmit={onSubmit} />
      ));

      const submitButton = screen.getByTestId('submit-button');
      await fireEvent.click(submitButton);

      expect(onSubmit).not.toHaveBeenCalled();
    });

    it('does not call onSubmit when only whitespace', async () => {
      const onSubmit = vi.fn();

      render(() => (
        <InstructionsCard onSubmit={onSubmit} />
      ));

      const input = screen.getByTestId('instructions-input');
      await fireEvent.input(input, { target: { value: '   ' } });

      const submitButton = screen.getByTestId('submit-button');
      await fireEvent.click(submitButton);

      expect(onSubmit).not.toHaveBeenCalled();
    });
  });

  describe('Submission States', () => {
    it('sets data-submission-state attribute', () => {
      render(() => (
        <InstructionsCard onSubmit={() => {}} submissionState="submitting" />
      ));

      const card = screen.getByTestId('instructions-card');
      expect(card.getAttribute('data-submission-state')).toBe('submitting');
    });

    it('shows spinner when submitting', () => {
      render(() => (
        <InstructionsCard onSubmit={() => {}} submissionState="submitting" />
      ));

      const spinner = screen.getByTestId('spinner');
      expect(spinner).toBeTruthy();
    });

    it('shows spinner when unconfirmed', () => {
      render(() => (
        <InstructionsCard onSubmit={() => {}} submissionState="unconfirmed" />
      ));

      const spinner = screen.getByTestId('spinner');
      expect(spinner).toBeTruthy();
    });

    it('shows unconfirmed indicator when in unconfirmed state', () => {
      render(() => (
        <InstructionsCard onSubmit={() => {}} submissionState="unconfirmed" />
      ));

      const indicator = screen.getByTestId('unconfirmed-indicator');
      expect(indicator).toBeTruthy();
      expect(indicator.textContent).toContain('Waiting for server');
    });

    it('shows confirmed indicator when in confirmed state', () => {
      render(() => (
        <InstructionsCard onSubmit={() => {}} submissionState="confirmed" />
      ));

      const indicator = screen.getByTestId('confirmed-indicator');
      expect(indicator).toBeTruthy();
      expect(indicator.textContent).toContain('successfully');
    });
  });

  describe('Fork Mode', () => {
    it('sets data-fork-mode attribute', () => {
      render(() => (
        <InstructionsCard onSubmit={() => {}} isForkMode={true} />
      ));

      const card = screen.getByTestId('instructions-card');
      expect(card.getAttribute('data-fork-mode')).toBe('true');
    });

    it('shows fork indicator when in fork mode', () => {
      render(() => (
        <InstructionsCard onSubmit={() => {}} isForkMode={true} />
      ));

      const indicator = screen.getByTestId('fork-indicator');
      expect(indicator).toBeTruthy();
      expect(indicator.textContent).toContain('Fork Point');
    });

    it('does not show fork indicator when not in fork mode', () => {
      render(() => (
        <InstructionsCard onSubmit={() => {}} isForkMode={false} />
      ));

      const indicator = screen.queryByTestId('fork-indicator');
      expect(indicator).toBeFalsy();
    });

    it('applies yellow accent border in fork mode', () => {
      render(() => (
        <InstructionsCard onSubmit={() => {}} isForkMode={true} />
      ));

      const card = screen.getByTestId('instructions-card');
      expect(card.classList.contains('border-yellow-500/50')).toBe(true);
    });
  });

  describe('Context Indicator', () => {
    it('shows context indicator when contextUsagePercent is provided', () => {
      render(() => (
        <InstructionsCard onSubmit={() => {}} contextUsagePercent={50} />
      ));

      const indicator = screen.getByTestId('context-indicator');
      expect(indicator).toBeTruthy();
    });

    it('does not show context indicator when contextUsagePercent is not provided', () => {
      render(() => (
        <InstructionsCard onSubmit={() => {}} />
      ));

      const indicator = screen.queryByTestId('context-indicator');
      expect(indicator).toBeFalsy();
    });

    it('context indicator shows correct percentage in title', () => {
      render(() => (
        <InstructionsCard onSubmit={() => {}} contextUsagePercent={75} />
      ));

      const indicator = screen.getByTestId('context-indicator');
      expect(indicator.getAttribute('title')).toContain('75%');
    });
  });

  describe('Keyboard Shortcuts', () => {
    it('submits on Ctrl+Enter', async () => {
      const onSubmit = vi.fn();

      render(() => (
        <InstructionsCard onSubmit={onSubmit} />
      ));

      const input = screen.getByTestId('instructions-input');
      await fireEvent.input(input, { target: { value: 'Test text' } });
      await fireEvent.keyDown(input, { key: 'Enter', ctrlKey: true });

      expect(onSubmit).toHaveBeenCalledWith('Test text');
    });

    it('submits on Meta+Enter (Mac)', async () => {
      const onSubmit = vi.fn();

      render(() => (
        <InstructionsCard onSubmit={onSubmit} />
      ));

      const input = screen.getByTestId('instructions-input');
      await fireEvent.input(input, { target: { value: 'Test text' } });
      await fireEvent.keyDown(input, { key: 'Enter', metaKey: true });

      expect(onSubmit).toHaveBeenCalledWith('Test text');
    });

    it('does not submit on Enter without modifier', async () => {
      const onSubmit = vi.fn();

      render(() => (
        <InstructionsCard onSubmit={onSubmit} />
      ));

      const input = screen.getByTestId('instructions-input');
      await fireEvent.input(input, { target: { value: 'Test text' } });
      await fireEvent.keyDown(input, { key: 'Enter' });

      expect(onSubmit).not.toHaveBeenCalled();
    });
  });

  describe('Accessibility', () => {
    it('input has proper aria-label', () => {
      render(() => (
        <InstructionsCard onSubmit={() => {}} />
      ));

      const input = screen.getByTestId('instructions-input');
      expect(input.getAttribute('aria-label')).toBe('Instructions input');
    });

    it('models button has proper aria-label', () => {
      render(() => (
        <InstructionsCard onSubmit={() => {}} />
      ));

      const button = screen.getByTestId('models-button');
      expect(button.getAttribute('aria-label')).toBe('Select model');
    });

    it('options button has proper aria-label', () => {
      render(() => (
        <InstructionsCard onSubmit={() => {}} />
      ));

      const button = screen.getByTestId('options-button');
      expect(button.getAttribute('aria-label')).toBe('Options');
    });

    it('submit button has proper aria-label', () => {
      render(() => (
        <InstructionsCard onSubmit={() => {}} />
      ));

      const button = screen.getByTestId('submit-button');
      expect(button.getAttribute('aria-label')).toBe('Submit instructions');
    });

    it('submit button has stop aria-label when processing', () => {
      render(() => (
        <InstructionsCard onSubmit={() => {}} isProcessing={true} />
      ));

      const button = screen.getByTestId('submit-button');
      expect(button.getAttribute('aria-label')).toBe('Stop agent');
    });
  });

  describe('Event Propagation', () => {
    it('stops propagation on button clicks', async () => {
      const onParentClick = vi.fn();

      render(() => (
        <div onClick={onParentClick}>
          <InstructionsCard
            onSubmit={() => {}}
            onModelsClick={() => {}}
            onOptionsClick={() => {}}
          />
        </div>
      ));

      const modelsButton = screen.getByTestId('models-button');
      await fireEvent.click(modelsButton);
      expect(onParentClick).toHaveBeenCalledTimes(0);

      const optionsButton = screen.getByTestId('options-button');
      await fireEvent.click(optionsButton);
      expect(onParentClick).toHaveBeenCalledTimes(0);
    });
  });
});
