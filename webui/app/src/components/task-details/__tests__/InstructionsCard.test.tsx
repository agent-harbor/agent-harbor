/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * M0.6: InstructionsCard Component Tests
 *
 * Comprehensive test suite for the InstructionsCard component covering:
 * - Text input functionality
 * - Submission handling
 * - Action bar buttons (models dropdown, options, go/stop)
 * - Submission states
 * - Fork mode styling
 * - Context indicator
 * - Keyboard shortcuts
 */

import { describe, it, expect, vi, afterEach } from 'vitest';
import { render, screen, cleanup, fireEvent } from '@solidjs/testing-library';
import { createSignal } from 'solid-js';

import {
  InstructionsCard,
  type SubmissionState,
} from '@agent-harbor/webui-shared/components/task-details/InstructionsCard';

describe('M0.6: InstructionsCard Component Tests', () => {
  afterEach(() => {
    cleanup();
  });

  describe('Basic Rendering', () => {
    it('renders instructions card with input', () => {
      render(() => <InstructionsCard onSubmit={() => {}} />);

      const card = screen.getByTestId('instructions-card');
      expect(card).toBeTruthy();

      const input = screen.getByTestId('instructions-input');
      expect(input).toBeTruthy();
    });

    it('renders with placeholder text', () => {
      render(() => <InstructionsCard onSubmit={() => {}} placeholder="Custom placeholder" />);

      const input = screen.getByTestId('instructions-input');
      expect(input.getAttribute('placeholder')).toBe('Custom placeholder');
    });

    it('renders with default placeholder when not provided', () => {
      render(() => <InstructionsCard onSubmit={() => {}} />);

      const input = screen.getByTestId('instructions-input');
      expect(input.getAttribute('placeholder')).toBe('Enter your instructions...');
    });

    it('renders with initial text', () => {
      render(() => <InstructionsCard onSubmit={() => {}} initialText="Initial instructions" />);

      const input = screen.getByTestId('instructions-input') as HTMLTextAreaElement;
      expect(input.value).toBe('Initial instructions');
    });
  });

  describe('Text Input', () => {
    it('updates text when user types', async () => {
      render(() => <InstructionsCard onSubmit={() => {}} />);

      const input = screen.getByTestId('instructions-input') as HTMLTextAreaElement;
      await fireEvent.input(input, { target: { value: 'New text' } });

      expect(input.value).toBe('New text');
    });

    it('disables input when disabled prop is true', () => {
      render(() => <InstructionsCard onSubmit={() => {}} disabled={true} />);

      const input = screen.getByTestId('instructions-input');
      expect(input.hasAttribute('disabled')).toBe(true);
    });

    it('says why it is disabled, under the field', () => {
      render(() => (
        <InstructionsCard onSubmit={() => {}} disabled disabledReason="The session has ended." />
      ));
      const reason = screen.getByTestId('instructions-disabled-reason');
      expect(reason.textContent).toBe('The session has ended.');
      expect(screen.getByTestId('instructions-input').getAttribute('aria-describedby')).toBe(
        reason.id,
      );
    });

    it('attaches validation errors to the field', () => {
      render(() => (
        <InstructionsCard onSubmit={() => {}} validationErrors={['Select at least one model']} />
      ));
      const errors = screen.getByTestId('validation-errors');
      expect(errors.textContent).toContain('Select at least one model');
      const input = screen.getByTestId('instructions-input');
      expect(input.getAttribute('aria-invalid')).toBe('true');
      expect(input.getAttribute('aria-describedby')).toBe(errors.id);
    });

    it('shows the remove-draft button in the bottom row', () => {
      let removed = 0;
      render(() => <InstructionsCard onSubmit={() => {}} onRemove={() => removed++} />);
      const row = screen.getByTestId('instructions-bottom-row');
      const remove = screen.getByRole('button', { name: 'Remove draft' });
      expect(row.contains(remove)).toBe(true);
      fireEvent.click(remove);
      expect(removed).toBe(1);
    });

    it('disables input when submitting', () => {
      render(() => <InstructionsCard onSubmit={() => {}} submissionState="submitting" />);

      const input = screen.getByTestId('instructions-input');
      expect(input.hasAttribute('disabled')).toBe(true);
    });
  });

  describe('Action Bar', () => {
    it('renders options button', () => {
      render(() => <InstructionsCard onSubmit={() => {}} />);

      const optionsButton = screen.getByTestId('options-button');
      expect(optionsButton).toBeTruthy();
    });

    it('renders submit button', () => {
      render(() => <InstructionsCard onSubmit={() => {}} />);

      const submitButton = screen.getByTestId('submit-button');
      expect(submitButton).toBeTruthy();
    });

    it('calls onOptionsClick when options button clicked', async () => {
      const onOptionsClick = vi.fn();

      render(() => <InstructionsCard onSubmit={() => {}} onOptionsClick={onOptionsClick} />);

      const optionsButton = screen.getByTestId('options-button');
      await fireEvent.click(optionsButton);

      expect(onOptionsClick).toHaveBeenCalledTimes(1);
    });
  });

  describe('Submit Button', () => {
    it('shows Go label in idle state', () => {
      render(() => <InstructionsCard onSubmit={() => {}} initialText="Some text" />);

      const submitButton = screen.getByTestId('submit-button');
      expect(submitButton.textContent).toContain('Go');
    });

    it('shows Stop label in the danger style when processing', () => {
      render(() => <InstructionsCard onSubmit={() => {}} isProcessing={true} />);

      const submitButton = screen.getByTestId('submit-button');
      expect(submitButton.textContent).toContain('Stop');
      expect(submitButton.classList.contains('btn-danger')).toBe(true);
    });

    // instruction-card.md CARD-23, CARD-33: while the agent works, a typed
    // instruction is sent (queued) by the primary button, and Stop is a
    // separate button beside it.
    it('sends a typed instruction while processing, with Stop beside it', async () => {
      const onSubmit = vi.fn();
      const onStop = vi.fn();
      render(() => (
        <InstructionsCard
          onSubmit={onSubmit}
          onStop={onStop}
          isProcessing={true}
          initialText="Also update the changelog"
        />
      ));

      await fireEvent.click(screen.getByTestId('submit-button'));
      expect(onStop).not.toHaveBeenCalled();
      expect(onSubmit).toHaveBeenCalledTimes(1);
      await fireEvent.click(screen.getByRole('button', { name: 'Stop agent' }));
      expect(onStop).toHaveBeenCalledTimes(1);
    });

    it('while processing, typing brings Go back with a secondary Stop beside it; clearing restores Stop in its place', async () => {
      render(() => <InstructionsCard onSubmit={() => {}} isProcessing={true} />);

      const submitButton = screen.getByTestId('submit-button') as HTMLButtonElement;
      expect(screen.queryByTestId('stop-button')).toBeNull();
      expect(submitButton.disabled).toBe(false);

      const input = screen.getByTestId('instructions-input');
      await fireEvent.input(input, { target: { value: 'Also run the linter' } });
      expect(submitButton.textContent).toContain('Go');
      expect(submitButton.classList.contains('btn-primary')).toBe(true);
      expect(submitButton.classList.contains('btn-danger')).toBe(false);
      expect(submitButton.getAttribute('aria-label')).toBe('Submit instructions');
      const stopButton = screen.getByTestId('stop-button');
      // Stop beside Go is secondary: neither the brand primary nor the danger fill.
      expect(stopButton.classList.contains('btn-secondary')).toBe(true);
      expect(stopButton.classList.contains('btn-primary')).toBe(false);
      expect(stopButton.textContent).toContain('Stop');

      // Whitespace alone cannot be sent: Stop takes Go's place again.
      await fireEvent.input(input, { target: { value: '   ' } });
      expect(screen.queryByTestId('stop-button')).toBeNull();
      expect(submitButton.textContent).toContain('Stop');
      expect(submitButton.classList.contains('btn-danger')).toBe(true);
    });

    it('the Stop beside Go stops the agent and sends nothing', async () => {
      const onSubmit = vi.fn();
      const onStop = vi.fn();
      render(() => <InstructionsCard onSubmit={onSubmit} onStop={onStop} isProcessing={true} />);

      await fireEvent.input(screen.getByTestId('instructions-input'), {
        target: { value: 'Not yet' },
      });
      await fireEvent.click(screen.getByTestId('stop-button'));

      expect(onStop).toHaveBeenCalledTimes(1);
      expect(onSubmit).not.toHaveBeenCalled();
      // The typed instruction stays, with Go and Stop beside it.
      expect((screen.getByTestId('instructions-input') as HTMLTextAreaElement).value).toBe(
        'Not yet',
      );
      expect(screen.getByTestId('submit-button').textContent).toContain('Go');
    });

    it('Enter while processing sends the typed instruction (queued), not Stop', async () => {
      const onSubmit = vi.fn();
      const onStop = vi.fn();
      render(() => <InstructionsCard onSubmit={onSubmit} onStop={onStop} isProcessing={true} />);

      const input = screen.getByTestId('instructions-input');
      await fireEvent.input(input, { target: { value: '  Then commit  ' } });
      await fireEvent.keyDown(input, { key: 'Enter' });

      expect(onSubmit).toHaveBeenCalledWith('Then commit');
      expect(onStop).not.toHaveBeenCalled();
    });

    it('says in the placeholder that what is sent while the agent works is queued', () => {
      render(() => <InstructionsCard onSubmit={() => {}} isProcessing={true} />);

      const input = screen.getByTestId('instructions-input');
      expect(input.getAttribute('placeholder')).toContain('queued');
      cleanup();
      // A page's own placeholder is kept.
      render(() => (
        <InstructionsCard
          onSubmit={() => {}}
          isProcessing={true}
          placeholder="Message the Manager"
        />
      ));
      expect(screen.getByTestId('instructions-input').getAttribute('placeholder')).toBe(
        'Message the Manager',
      );
    });

    it('is the primary button, disabled without text', async () => {
      render(() => <InstructionsCard onSubmit={() => {}} />);

      const submitButton = screen.getByTestId('submit-button') as HTMLButtonElement;
      expect(submitButton.classList.contains('btn-primary')).toBe(true);
      expect(submitButton.disabled).toBe(true);
      await fireEvent.input(screen.getByTestId('instructions-input'), {
        target: { value: 'Some text' },
      });
      expect(submitButton.classList.contains('btn-primary')).toBe(true);
    });

    it('keeps the Go label with a spinner when submitting', () => {
      render(() => <InstructionsCard onSubmit={() => {}} submissionState="submitting" />);

      const submitButton = screen.getByTestId('submit-button');
      expect(submitButton.textContent).toContain('Go');
      expect(submitButton.getAttribute('aria-busy')).toBe('true');
      // The spinner is the shared busy primary's (.btn-primary[aria-busy]).
      expect(submitButton.className).toContain('btn-primary');
    });

    it('keeps the Go label with a spinner when unconfirmed', () => {
      render(() => <InstructionsCard onSubmit={() => {}} submissionState="unconfirmed" />);

      const submitButton = screen.getByTestId('submit-button');
      expect(submitButton.textContent).toContain('Go');
      expect(submitButton.getAttribute('aria-busy')).toBe('true');
      // The spinner is the shared busy primary's (.btn-primary[aria-busy]).
      expect(submitButton.className).toContain('btn-primary');
    });

    it('disables submit button when text is empty', () => {
      render(() => <InstructionsCard onSubmit={() => {}} />);

      const submitButton = screen.getByTestId('submit-button');
      expect(submitButton.hasAttribute('disabled')).toBe(true);
    });

    it('enables submit button when text is not empty', async () => {
      render(() => <InstructionsCard onSubmit={() => {}} />);

      const input = screen.getByTestId('instructions-input');
      await fireEvent.input(input, { target: { value: 'Some text' } });

      const submitButton = screen.getByTestId('submit-button');
      expect(submitButton.hasAttribute('disabled')).toBe(false);
    });
  });

  describe('Submission Handling', () => {
    it('calls onSubmit with trimmed text when submit button clicked', async () => {
      const onSubmit = vi.fn();

      render(() => <InstructionsCard onSubmit={onSubmit} />);

      const input = screen.getByTestId('instructions-input');
      await fireEvent.input(input, { target: { value: '  My instructions  ' } });

      const submitButton = screen.getByTestId('submit-button');
      await fireEvent.click(submitButton);

      expect(onSubmit).toHaveBeenCalledWith('My instructions');
    });

    // CARD-32: the text clears only when the server accepts it. A page that
    // marks the send as submitting from its onSubmit (the task page) gets the
    // text cleared on confirmed, and kept when the send ends without it.
    it('clears the text when the send the page marked as submitting is confirmed', async () => {
      const [state, setState] = createSignal<SubmissionState>('idle');
      render(() => (
        <InstructionsCard onSubmit={() => setState('submitting')} submissionState={state()} />
      ));
      const input = screen.getByTestId('instructions-input') as HTMLTextAreaElement;

      await fireEvent.input(input, { target: { value: 'Also update the changelog' } });
      await fireEvent.click(screen.getByTestId('submit-button'));
      expect(input.value).toBe('Also update the changelog');
      setState('confirmed');
      expect(input.value).toBe('');
      setState('idle');

      // Refused (the page returns to idle without confirming): the text stays.
      await fireEvent.input(input, { target: { value: 'Refused one' } });
      await fireEvent.click(screen.getByTestId('submit-button'));
      setState('idle');
      expect(input.value).toBe('Refused one');
      // A later confirmed state of someone else's send does not clear it.
      setState('confirmed');
      expect(input.value).toBe('Refused one');
    });

    it('calls onStop when Stop is clicked during processing', async () => {
      const onStop = vi.fn();

      render(() => <InstructionsCard onSubmit={() => {}} onStop={onStop} isProcessing={true} />);

      const submitButton = screen.getByTestId('submit-button');
      await fireEvent.click(submitButton);

      expect(onStop).toHaveBeenCalledTimes(1);
    });

    it('does not call onSubmit when text is empty', async () => {
      const onSubmit = vi.fn();

      render(() => <InstructionsCard onSubmit={onSubmit} />);

      const submitButton = screen.getByTestId('submit-button');
      await fireEvent.click(submitButton);

      expect(onSubmit).not.toHaveBeenCalled();
    });

    it('does not call onSubmit when only whitespace', async () => {
      const onSubmit = vi.fn();

      render(() => <InstructionsCard onSubmit={onSubmit} />);

      const input = screen.getByTestId('instructions-input');
      await fireEvent.input(input, { target: { value: '   ' } });

      const submitButton = screen.getByTestId('submit-button');
      await fireEvent.click(submitButton);

      expect(onSubmit).not.toHaveBeenCalled();
    });
  });

  describe('Submission States', () => {
    it('sets data-submission-state attribute', () => {
      render(() => <InstructionsCard onSubmit={() => {}} submissionState="submitting" />);

      const card = screen.getByTestId('instructions-card');
      expect(card.getAttribute('data-submission-state')).toBe('submitting');
    });

    it('shows unconfirmed indicator when in unconfirmed state', () => {
      render(() => <InstructionsCard onSubmit={() => {}} submissionState="unconfirmed" />);

      const indicator = screen.getByTestId('unconfirmed-indicator');
      expect(indicator).toBeTruthy();
      expect(indicator.textContent).toContain('Waiting for server');
    });

    it('shows confirmed indicator when in confirmed state', () => {
      render(() => <InstructionsCard onSubmit={() => {}} submissionState="confirmed" />);

      const indicator = screen.getByTestId('confirmed-indicator');
      expect(indicator).toBeTruthy();
      expect(indicator.textContent).toContain('successfully');
    });
  });

  describe('Fork Mode', () => {
    it('sets data-fork-mode attribute', () => {
      render(() => <InstructionsCard onSubmit={() => {}} isForkMode={true} />);

      const card = screen.getByTestId('instructions-card');
      expect(card.getAttribute('data-fork-mode')).toBe('true');
    });

    it('shows fork indicator when in fork mode', () => {
      render(() => <InstructionsCard onSubmit={() => {}} isForkMode={true} />);

      const indicator = screen.getByTestId('fork-indicator');
      expect(indicator).toBeTruthy();
      expect(indicator.textContent).toContain('Fork Instructions');
    });

    it('does not show fork indicator when not in fork mode', () => {
      render(() => <InstructionsCard onSubmit={() => {}} isForkMode={false} />);

      const indicator = screen.queryByTestId('fork-indicator');
      expect(indicator).toBeFalsy();
    });

    it('keeps its normal edge in fork mode (the operator, 2026-11-25: no yellow borders)', () => {
      render(() => <InstructionsCard onSubmit={() => {}} isForkMode={true} />);

      const card = screen.getByTestId('instructions-card');
      expect(card.className).not.toMatch(/status-waiting/);
      expect(card.classList.contains('border-bdr-interactive')).toBe(true);
      expect(screen.getByTestId('fork-indicator').className).not.toMatch(/border/);
    });

    it("the label's × cancels the fork; without a handler there is no ×", () => {
      const onCancelFork = vi.fn();
      render(() => (
        <InstructionsCard onSubmit={() => {}} isForkMode={true} onCancelFork={onCancelFork} />
      ));
      fireEvent.click(screen.getByRole('button', { name: 'Cancel the fork' }));
      expect(onCancelFork).toHaveBeenCalledTimes(1);
      cleanup();
      render(() => <InstructionsCard onSubmit={() => {}} isForkMode={true} />);
      expect(screen.queryByRole('button', { name: 'Cancel the fork' })).toBeNull();
    });

    it('Esc in the field cancels the fork and is marked handled', () => {
      const onCancelFork = vi.fn();
      const onPromptKeyDown = vi.fn();
      render(() => (
        <InstructionsCard
          onSubmit={() => {}}
          isForkMode={true}
          onCancelFork={onCancelFork}
          onPromptKeyDown={onPromptKeyDown}
        />
      ));
      const escape = new KeyboardEvent('keydown', {
        key: 'Escape',
        bubbles: true,
        cancelable: true,
      });
      screen.getByTestId('instructions-input').dispatchEvent(escape);
      expect(onCancelFork).toHaveBeenCalledTimes(1);
      expect(escape.defaultPrevented).toBe(true);
      expect(onPromptKeyDown).not.toHaveBeenCalled();
    });

    it('inline at its fork point the card has no label (its place says it), only the ×; both it and Esc cancel', () => {
      const onCancelFork = vi.fn();
      render(() => (
        <InstructionsCard
          onSubmit={() => {}}
          isForkMode={true}
          forkEdge="inline"
          forkFrom="10:42"
          onCancelFork={onCancelFork}
        />
      ));
      expect(screen.queryByTestId('fork-indicator')).toBeNull();
      expect(screen.getByTestId('fork-inline-header').textContent).toBe('');
      const dismiss = screen.getByRole('button', { name: 'Cancel the fork' });
      expect(dismiss.getAttribute('data-testid')).toBe('fork-inline-dismiss');
      fireEvent.click(dismiss);
      expect(onCancelFork).toHaveBeenCalledTimes(1);
      fireEvent.keyDown(screen.getByTestId('instructions-input'), { key: 'Escape' });
      expect(onCancelFork).toHaveBeenCalledTimes(2);
    });

    it('inline without a cancel handler there is no ×', () => {
      render(() => <InstructionsCard onSubmit={() => {}} isForkMode={true} forkEdge="inline" />);
      expect(screen.queryByTestId('fork-inline-header')).toBeNull();
    });

    it('stuck to an edge, the header strip names the fork point and points at it; a click reveals it', () => {
      const [edge, setEdge] = createSignal<'inline' | 'top' | 'bottom'>('top');
      const onRevealFork = vi.fn();
      const onCancelFork = vi.fn();
      render(() => (
        <InstructionsCard
          onSubmit={() => {}}
          isForkMode={true}
          forkEdge={edge()}
          forkFrom="10:42"
          onRevealFork={onRevealFork}
          onCancelFork={onCancelFork}
        />
      ));
      const strip = () => screen.getByTestId('fork-indicator');
      expect(strip().textContent).toContain('Fork Instructions');
      expect(strip().textContent).toContain('from 10:42');
      expect(strip().getAttribute('data-edge')).toBe('top');
      expect(screen.getByTestId('fork-direction').textContent).toBe('↑');
      const reveal = screen.getByRole('button', { name: /scroll up to the fork point/ });
      fireEvent.click(reveal);
      expect(onRevealFork).toHaveBeenCalledTimes(1);

      setEdge('bottom');
      expect(screen.getByTestId('fork-direction').textContent).toBe('↓');
      expect(screen.getByRole('button', { name: /scroll down to the fork point/ })).toBeTruthy();
      fireEvent.click(screen.getByRole('button', { name: 'Cancel the fork' }));
      expect(onCancelFork).toHaveBeenCalledTimes(1);

      // Back at its point: the label goes.
      setEdge('inline');
      expect(screen.queryByTestId('fork-indicator')).toBeNull();
    });

    it('docked at the bottom (a fork point with no feed row) the label has no direction', () => {
      render(() => <InstructionsCard onSubmit={() => {}} isForkMode={true} />);
      expect(screen.getByTestId('fork-indicator').getAttribute('data-edge')).toBe('docked');
      expect(screen.queryByTestId('fork-direction')).toBeNull();
      expect(screen.queryByTestId('fork-reveal')).toBeNull();
    });

    it('Esc outside fork mode is left to the page', () => {
      const onCancelFork = vi.fn();
      render(() => <InstructionsCard onSubmit={() => {}} onCancelFork={onCancelFork} />);
      const escape = new KeyboardEvent('keydown', {
        key: 'Escape',
        bubbles: true,
        cancelable: true,
      });
      screen.getByTestId('instructions-input').dispatchEvent(escape);
      expect(onCancelFork).not.toHaveBeenCalled();
      expect(escape.defaultPrevented).toBe(false);
    });
  });

  describe('Context Indicator', () => {
    it('shows context indicator when contextUsagePercent is provided', () => {
      render(() => <InstructionsCard onSubmit={() => {}} contextUsagePercent={50} />);

      const indicator = screen.getByTestId('context-indicator');
      expect(indicator).toBeTruthy();
    });

    it('does not show context indicator when contextUsagePercent is not provided', () => {
      render(() => <InstructionsCard onSubmit={() => {}} />);

      const indicator = screen.queryByTestId('context-indicator');
      expect(indicator).toBeFalsy();
    });

    it('context indicator shows correct percentage in title', () => {
      render(() => <InstructionsCard onSubmit={() => {}} contextUsagePercent={75} />);

      const indicator = screen.getByTestId('context-indicator');
      expect(indicator.getAttribute('title')).toContain('75%');
    });
  });

  describe('Keyboard Shortcuts', () => {
    it('submits on Ctrl+Enter', async () => {
      const onSubmit = vi.fn();

      render(() => <InstructionsCard onSubmit={onSubmit} />);

      const input = screen.getByTestId('instructions-input');
      await fireEvent.input(input, { target: { value: 'Test text' } });
      await fireEvent.keyDown(input, { key: 'Enter', ctrlKey: true });

      expect(onSubmit).toHaveBeenCalledWith('Test text');
    });

    it('submits on Meta+Enter (Mac)', async () => {
      const onSubmit = vi.fn();

      render(() => <InstructionsCard onSubmit={onSubmit} />);

      const input = screen.getByTestId('instructions-input');
      await fireEvent.input(input, { target: { value: 'Test text' } });
      await fireEvent.keyDown(input, { key: 'Enter', metaKey: true });

      expect(onSubmit).toHaveBeenCalledWith('Test text');
    });

    it('submits on Enter and leaves Shift+Enter to the text area (CARD-31)', async () => {
      const onSubmit = vi.fn();

      render(() => <InstructionsCard onSubmit={onSubmit} />);

      const input = screen.getByTestId('instructions-input');
      await fireEvent.input(input, { target: { value: 'Test text' } });
      await fireEvent.keyDown(input, { key: 'Enter', shiftKey: true });
      expect(onSubmit).not.toHaveBeenCalled();
      await fireEvent.keyDown(input, { key: 'Enter' });

      expect(onSubmit).toHaveBeenCalledWith('Test text');
    });
  });

  describe('Accessibility', () => {
    it('input has proper aria-label', () => {
      render(() => <InstructionsCard onSubmit={() => {}} />);

      const input = screen.getByTestId('instructions-input');
      expect(input.getAttribute('aria-label')).toBe('Instructions input');
    });

    it('options button has proper aria-label', () => {
      render(() => <InstructionsCard onSubmit={() => {}} />);

      const button = screen.getByTestId('options-button');
      expect(button.getAttribute('aria-label')).toBe('Launch options');
    });

    it('submit button has proper aria-label', () => {
      render(() => <InstructionsCard onSubmit={() => {}} />);

      const button = screen.getByTestId('submit-button');
      expect(button.getAttribute('aria-label')).toBe('Submit instructions');
    });

    it('submit button has stop aria-label when processing', () => {
      render(() => <InstructionsCard onSubmit={() => {}} isProcessing={true} />);

      const button = screen.getByTestId('submit-button');
      expect(button.getAttribute('aria-label')).toBe('Stop agent');
    });
  });

  describe('Event Propagation', () => {
    it('stops propagation on button clicks', async () => {
      const onParentClick = vi.fn();

      render(() => (
        <div onClick={onParentClick}>
          <InstructionsCard onSubmit={() => {}} onOptionsClick={() => {}} />
        </div>
      ));

      const optionsButton = screen.getByTestId('options-button');
      await fireEvent.click(optionsButton);
      expect(onParentClick).toHaveBeenCalledTimes(0);
    });
  });
});
