/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * M0.6: RanCard Component Tests
 *
 * Comprehensive test suite for the RanCard component covering:
 * - Command display with syntax highlighting
 * - Exit code coloring (green success, red failure)
 * - Pipeline visualization
 * - Output display with stderr indicator
 * - Running state with stop button
 * - Output size indicators
 */

import { describe, it, expect, vi, afterEach } from 'vitest';
import { render, screen, cleanup, fireEvent } from '@solidjs/testing-library';

import { RanCard, type PipelineStage } from '../RanCard';

describe('M0.6: RanCard Component Tests', () => {
  afterEach(() => {
    cleanup();
  });

  describe('Basic Rendering', () => {
    it('renders command display', () => {
      render(() => (
        <RanCard
          command="npm test"
          timestamp="10:30:00"
        />
      ));

      const card = screen.getByTestId('activity-card');
      expect(card).toBeTruthy();

      const commandDisplay = screen.getByTestId('command-display');
      expect(commandDisplay).toBeTruthy();
      expect(commandDisplay.textContent).toContain('npm');
      expect(commandDisplay.textContent).toContain('test');
    });

    it('renders with exit code badge', () => {
      render(() => (
        <RanCard
          command="npm test"
          exitCode={0}
          timestamp="10:30:00"
        />
      ));

      const exitBadge = screen.getByTestId('exit-code-badge');
      expect(exitBadge).toBeTruthy();
      expect(exitBadge.textContent).toContain('exit 0');
    });

    it('applies dimmed styling when isDimmed is true', () => {
      render(() => (
        <RanCard
          command="npm test"
          timestamp="10:30:00"
          isDimmed={true}
        />
      ));

      const card = screen.getByTestId('activity-card');
      expect(card.classList.contains('opacity-50')).toBe(true);
    });
  });

  describe('Exit Code Coloring', () => {
    it('shows green color for exit code 0 (success)', () => {
      render(() => (
        <RanCard
          command="npm test"
          exitCode={0}
          timestamp="10:30:00"
        />
      ));

      const exitBadge = screen.getByTestId('exit-code-badge');
      // Should have green styling
      expect(exitBadge.classList.contains('text-green-400')).toBe(true);
      expect(exitBadge.textContent).toContain('✓');
    });

    it('shows red color for non-zero exit code (failure)', () => {
      render(() => (
        <RanCard
          command="npm test"
          exitCode={1}
          timestamp="10:30:00"
        />
      ));

      const exitBadge = screen.getByTestId('exit-code-badge');
      // Should have red styling
      expect(exitBadge.classList.contains('text-red-400')).toBe(true);
      expect(exitBadge.textContent).toContain('✗');
    });

    it('shows cyan color for running state (no exit code)', () => {
      render(() => (
        <RanCard
          command="npm test"
          isRunning={true}
          timestamp="10:30:00"
        />
      ));

      const exitBadge = screen.getByTestId('exit-code-badge');
      // Should have cyan styling for running
      expect(exitBadge.classList.contains('text-cyan-400')).toBe(true);
      expect(exitBadge.textContent).toContain('Running');
    });
  });

  describe('Pipeline Visualization', () => {
    it('shows pipeline visualization for multi-stage commands', () => {
      const stages: PipelineStage[] = [
        { command: 'cat', exitCode: 0, outputBytes: 1024, skipped: false },
        { command: 'grep', exitCode: 0, outputBytes: 512, skipped: false },
        { command: 'wc', exitCode: 0, outputBytes: 16, skipped: false },
      ];

      render(() => (
        <RanCard
          command="cat file.txt | grep pattern | wc -l"
          pipelineStages={stages}
          exitCode={0}
          timestamp="10:30:00"
        />
      ));

      const pipeline = screen.getByTestId('pipeline-visualization');
      expect(pipeline).toBeTruthy();

      // Should show all stages
      expect(screen.getByTestId('pipeline-stage-0')).toBeTruthy();
      expect(screen.getByTestId('pipeline-stage-1')).toBeTruthy();
      expect(screen.getByTestId('pipeline-stage-2')).toBeTruthy();
    });

    it('shows green for successful pipeline stages', () => {
      // Need at least 2 stages to show pipeline visualization
      const stages: PipelineStage[] = [
        { command: 'echo', exitCode: 0, outputBytes: 10, skipped: false },
        { command: 'cat', exitCode: 0, outputBytes: 10, skipped: false },
      ];

      render(() => (
        <RanCard
          command="echo hello | cat"
          pipelineStages={stages}
          exitCode={0}
          timestamp="10:30:00"
        />
      ));

      const stage = screen.getByTestId('pipeline-stage-0');
      expect(stage.classList.contains('text-green-400')).toBe(true);
    });

    it('shows red for failed pipeline stages', () => {
      // Need at least 2 stages to show pipeline visualization
      const stages: PipelineStage[] = [
        { command: 'false', exitCode: 1, outputBytes: 0, skipped: false },
        { command: 'echo', exitCode: null, outputBytes: 0, skipped: true },
      ];

      render(() => (
        <RanCard
          command="false | echo"
          pipelineStages={stages}
          exitCode={1}
          timestamp="10:30:00"
        />
      ));

      const stage = screen.getByTestId('pipeline-stage-0');
      expect(stage.classList.contains('text-red-400')).toBe(true);
    });

    it('shows gray for skipped pipeline stages', () => {
      const stages: PipelineStage[] = [
        { command: 'false', exitCode: 1, outputBytes: 0, skipped: false },
        { command: 'echo', exitCode: null, outputBytes: 0, skipped: true },
      ];

      render(() => (
        <RanCard
          command="false && echo never"
          pipelineStages={stages}
          exitCode={1}
          timestamp="10:30:00"
        />
      ));

      const skippedStage = screen.getByTestId('pipeline-stage-1');
      expect(skippedStage.classList.contains('text-gray-500')).toBe(true);
    });

    it('shows output size in pipeline stages', () => {
      // Need at least 2 stages to show pipeline visualization
      const stages: PipelineStage[] = [
        { command: 'cat', exitCode: 0, outputBytes: 2048, skipped: false },
        { command: 'head', exitCode: 0, outputBytes: 100, skipped: false },
      ];

      render(() => (
        <RanCard
          command="cat file.txt | head"
          pipelineStages={stages}
          exitCode={0}
          timestamp="10:30:00"
        />
      ));

      const stage = screen.getByTestId('pipeline-stage-0');
      expect(stage.textContent).toContain('2.0KB');
    });

    it('does not show pipeline for single-stage commands', () => {
      const stages: PipelineStage[] = [
        { command: 'ls', exitCode: 0, outputBytes: 100, skipped: false },
      ];

      render(() => (
        <RanCard
          command="ls"
          pipelineStages={stages}
          exitCode={0}
          timestamp="10:30:00"
        />
      ));

      // Single stage should not show pipeline visualization
      const pipeline = screen.queryByTestId('pipeline-visualization');
      expect(pipeline).toBeFalsy();
    });
  });

  describe('Output Display', () => {
    it('renders output when provided', () => {
      // Use template literal to properly create multi-line output
      const output = `hello
world`;

      render(() => (
        <RanCard
          command="echo hello"
          output={output}
          exitCode={0}
          timestamp="10:30:00"
        />
      ));

      const outputDisplay = screen.getByTestId('output-display');
      expect(outputDisplay).toBeTruthy();
      expect(outputDisplay.textContent).toContain('hello');
      expect(outputDisplay.textContent).toContain('world');
    });

    it('shows line numbers in output', () => {
      // Use template literal to properly create multi-line output
      const output = `line 1
line 2
line 3`;

      render(() => (
        <RanCard
          command="echo test"
          output={output}
          exitCode={0}
          timestamp="10:30:00"
        />
      ));

      expect(screen.getByTestId('output-line-0')).toBeTruthy();
      expect(screen.getByTestId('output-line-1')).toBeTruthy();
      expect(screen.getByTestId('output-line-2')).toBeTruthy();
    });

    it('highlights stderr lines with red gutter', () => {
      // Use template literal to properly create multi-line output
      const output = `normal output
error: something failed
more output`;

      render(() => (
        <RanCard
          command="test"
          output={output}
          exitCode={1}
          timestamp="10:30:00"
        />
      ));

      // The error line (line 1, 0-indexed) should have red styling
      const errorLine = screen.getByTestId('output-line-1');
      expect(errorLine.classList.contains('bg-red-950/20')).toBe(true);
    });

    it('shows expand button for long output', () => {
      // Create output with more than 10 lines
      const longOutput = Array.from({ length: 20 }, (_, i) => `Line ${i + 1}`).join('\n');

      render(() => (
        <RanCard
          command="cat large-file"
          output={longOutput}
          exitCode={0}
          timestamp="10:30:00"
        />
      ));

      const expandButton = screen.getByTestId('output-expand-button');
      expect(expandButton).toBeTruthy();
      expect(expandButton.textContent).toContain('Show more');
      expect(expandButton.textContent).toContain('10 more lines');
    });

    it('expands output when expand button clicked', async () => {
      const longOutput = Array.from({ length: 20 }, (_, i) => `Line ${i + 1}`).join('\n');

      render(() => (
        <RanCard
          command="cat large-file"
          output={longOutput}
          exitCode={0}
          timestamp="10:30:00"
        />
      ));

      const expandButton = screen.getByTestId('output-expand-button');
      await fireEvent.click(expandButton);

      // After click, button should say "Show less"
      expect(expandButton.textContent).toContain('Show less');
    });

    it('shows output size indicator', () => {
      render(() => (
        <RanCard
          command="cat file"
          output="Some output content here"
          exitCode={0}
          timestamp="10:30:00"
        />
      ));

      const outputDisplay = screen.getByTestId('output-display');
      // Should show byte size and line count
      expect(outputDisplay.textContent).toMatch(/\d+B/);
      expect(outputDisplay.textContent).toContain('1 lines');
    });
  });

  describe('Running State', () => {
    it('shows running indicator when isRunning is true', () => {
      render(() => (
        <RanCard
          command="npm test"
          isRunning={true}
          timestamp="10:30:00"
        />
      ));

      const exitBadge = screen.getByTestId('exit-code-badge');
      expect(exitBadge.textContent).toContain('Running');
    });

    it('shows stop button when running and onStop provided', () => {
      const onStop = vi.fn();

      render(() => (
        <RanCard
          command="npm test"
          isRunning={true}
          onStop={onStop}
          timestamp="10:30:00"
        />
      ));

      const stopButton = screen.getByTestId('stop-button');
      expect(stopButton).toBeTruthy();
      expect(stopButton.textContent).toContain('Stop');
    });

    it('calls onStop when stop button clicked', async () => {
      const onStop = vi.fn();

      render(() => (
        <RanCard
          command="npm test"
          isRunning={true}
          onStop={onStop}
          timestamp="10:30:00"
        />
      ));

      const stopButton = screen.getByTestId('stop-button');
      await fireEvent.click(stopButton);

      expect(onStop).toHaveBeenCalledTimes(1);
    });

    it('does not show stop button when not running', () => {
      const onStop = vi.fn();

      render(() => (
        <RanCard
          command="npm test"
          exitCode={0}
          isRunning={false}
          onStop={onStop}
          timestamp="10:30:00"
        />
      ));

      const stopButton = screen.queryByTestId('stop-button');
      expect(stopButton).toBeFalsy();
    });
  });

  describe('Command Syntax Highlighting', () => {
    it('highlights command name', () => {
      render(() => (
        <RanCard
          command="npm install"
          timestamp="10:30:00"
        />
      ));

      const commandDisplay = screen.getByTestId('command-display');
      const cyanElement = commandDisplay.querySelector('.text-cyan-400');
      expect(cyanElement).toBeTruthy();
      expect(cyanElement?.textContent).toBe('npm');
    });

    it('highlights flags with yellow', () => {
      render(() => (
        <RanCard
          command="ls -la"
          timestamp="10:30:00"
        />
      ));

      const commandDisplay = screen.getByTestId('command-display');
      const yellowElement = commandDisplay.querySelector('.text-yellow-400');
      expect(yellowElement).toBeTruthy();
      expect(yellowElement?.textContent).toBe('-la');
    });

    it('highlights paths with blue', () => {
      render(() => (
        <RanCard
          command="cat /etc/hosts"
          timestamp="10:30:00"
        />
      ));

      const commandDisplay = screen.getByTestId('command-display');
      const blueElement = commandDisplay.querySelector('.text-blue-400');
      expect(blueElement).toBeTruthy();
      expect(blueElement?.textContent).toBe('/etc/hosts');
    });

    it('highlights quoted strings with green', () => {
      render(() => (
        <RanCard
          command='echo "hello world"'
          timestamp="10:30:00"
        />
      ));

      const commandDisplay = screen.getByTestId('command-display');
      const greenElement = commandDisplay.querySelector('.text-green-400');
      expect(greenElement).toBeTruthy();
      expect(greenElement?.textContent).toContain('hello world');
    });

    it('shows $ prompt prefix', () => {
      render(() => (
        <RanCard
          command="pwd"
          timestamp="10:30:00"
        />
      ));

      const commandDisplay = screen.getByTestId('command-display');
      expect(commandDisplay.textContent).toContain('$');
    });
  });

  describe('Copy Functionality', () => {
    it('copies command and output when card copy clicked', async () => {
      const writeText = vi.fn().mockResolvedValue(undefined);
      Object.assign(navigator, {
        clipboard: { writeText },
      });

      render(() => (
        <RanCard
          command="echo test"
          output="test"
          exitCode={0}
          timestamp="10:30:00"
        />
      ));

      const copyButton = screen.getByTestId('card-copy-button');
      await fireEvent.click(copyButton);

      // Should copy command, output, and exit code
      expect(writeText).toHaveBeenCalled();
      const calls = writeText.mock.calls;
      expect(calls.length).toBeGreaterThan(0);
      const copiedText = (calls[0] as [string])[0];
      expect(copiedText).toContain('$ echo test');
      expect(copiedText).toContain('test');
      expect(copiedText).toContain('Exit code: 0');
    });
  });

  describe('Styling', () => {
    it('applies Agent Harbor design system colors', () => {
      render(() => (
        <RanCard
          command="test"
          timestamp="10:30:00"
        />
      ));

      const card = screen.getByTestId('activity-card');
      expect(card.classList.contains('bg-gray-900')).toBe(true);
    });

    it('command display has monospace font', () => {
      render(() => (
        <RanCard
          command="test"
          timestamp="10:30:00"
        />
      ));

      const commandDisplay = screen.getByTestId('command-display');
      expect(commandDisplay.classList.contains('font-mono')).toBe(true);
    });
  });

  describe('Event Propagation', () => {
    it('stops propagation on stop button click', async () => {
      const onStop = vi.fn();
      const onCardClick = vi.fn();

      render(() => (
        <div onClick={onCardClick}>
          <RanCard
            command="npm test"
            isRunning={true}
            onStop={onStop}
            timestamp="10:30:00"
          />
        </div>
      ));

      const stopButton = screen.getByTestId('stop-button');
      await fireEvent.click(stopButton);

      expect(onStop).toHaveBeenCalledTimes(1);
      expect(onCardClick).toHaveBeenCalledTimes(0);
    });
  });
});
