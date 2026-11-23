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
      render(() => <RanCard command="npm test" timestamp="10:30:00" />);

      const card = screen.getByTestId('activity-card');
      expect(card).toBeTruthy();

      const commandDisplay = screen.getByTestId('command-display');
      expect(commandDisplay).toBeTruthy();
      expect(commandDisplay.textContent).toContain('npm');
      expect(commandDisplay.textContent).toContain('test');
    });

    it('renders command with success-colored command name for exit 0', () => {
      render(() => <RanCard command="npm test" exitCode={0} timestamp="10:30:00" />);

      const commandDisplay = screen.getByTestId('command-display');
      const successElement = commandDisplay.querySelector('[data-stage-status="ok"]');
      expect(successElement).toBeTruthy();
      expect(successElement?.textContent).toBe('npm');
    });

    it('shows the command once: in the body, not again in the header (AFP-AREQ3b)', () => {
      render(() => <RanCard command="printf 'build: ok'" timestamp="10:30:00" />);
      expect(screen.queryByTestId('card-title')).toBeNull();
      const card = screen.getByTestId('activity-card');
      expect(card.textContent!.split('printf').length - 1).toBe(1);
      expect(card.getAttribute('aria-label')).toContain("printf 'build: ok'");
    });

    it('a sender header does not repeat the command either', () => {
      render(() => <RanCard command="cargo test" senderName="Opus 4.7" timestamp="10:30:00" />);
      const card = screen.getByTestId('activity-card');
      expect(card.textContent!.split('cargo').length - 1).toBe(1);
    });

    it('applies dimmed styling when isDimmed is true', () => {
      render(() => <RanCard command="npm test" timestamp="10:30:00" isDimmed={true} />);

      const card = screen.getByTestId('activity-card');
      expect(card.classList.contains('opacity-50')).toBe(true);
    });
  });

  describe('Exit Code Coloring', () => {
    it('shows green-colored command name for exit code 0 (success)', () => {
      render(() => <RanCard command="npm test" exitCode={0} timestamp="10:30:00" />);

      const commandDisplay = screen.getByTestId('command-display');
      const successElement = commandDisplay.querySelector('[data-stage-status="ok"]');
      expect(successElement).toBeTruthy();
      expect(successElement?.textContent).toBe('npm');
    });

    it('shows red-colored command name for non-zero exit code (failure)', () => {
      render(() => <RanCard command="npm test" exitCode={1} timestamp="10:30:00" />);

      const commandDisplay = screen.getByTestId('command-display');
      const errorElement = commandDisplay.querySelector('[data-stage-status="failed"]');
      expect(errorElement).toBeTruthy();
      expect(errorElement?.textContent).toBe('npm');
    });

    it('shows pulsing dot for running state', () => {
      render(() => <RanCard command="npm test" isRunning={true} timestamp="10:30:00" />);

      const commandDisplay = screen.getByTestId('command-display');
      // Should have a pulsing dot indicator
      const pulsingDot = commandDisplay.querySelector('.animate-pulse');
      expect(pulsingDot).toBeTruthy();
    });
  });

  describe('Pipeline Command Display', () => {
    it('colors each command name by its stage status in pipeline', () => {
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

      const commandDisplay = screen.getByTestId('command-display');
      // All command names should be green (success)
      const successElements = commandDisplay.querySelectorAll('[data-stage-status="ok"]');
      expect(successElements.length).toBeGreaterThanOrEqual(3);
    });

    it('shows green-colored command name for successful stages', () => {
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

      const commandDisplay = screen.getByTestId('command-display');
      const successElements = commandDisplay.querySelectorAll('[data-stage-status="ok"]');
      expect(successElements.length).toBeGreaterThanOrEqual(2);
    });

    it('shows red-colored command name for failed stages', () => {
      const stages: PipelineStage[] = [
        { command: 'false', exitCode: 1, outputBytes: 0, skipped: false },
        { command: 'echo', exitCode: null, outputBytes: 0, skipped: true },
      ];

      render(() => (
        <RanCard command="false | echo" pipelineStages={stages} exitCode={1} timestamp="10:30:00" />
      ));

      const commandDisplay = screen.getByTestId('command-display');
      const errorElement = commandDisplay.querySelector('[data-stage-status="failed"]');
      expect(errorElement).toBeTruthy();
      expect(errorElement?.textContent).toBe('false');
    });

    it('shows muted-colored command name for skipped stages', () => {
      const stages: PipelineStage[] = [
        { command: 'false', exitCode: 1, outputBytes: 0, skipped: false },
        { command: 'echo', exitCode: null, outputBytes: 0, skipped: true },
      ];

      render(() => (
        <RanCard
          command="false | echo never"
          pipelineStages={stages}
          exitCode={1}
          timestamp="10:30:00"
        />
      ));

      const commandDisplay = screen.getByTestId('command-display');
      // The 'echo' command name should be muted (skipped)
      const mutedElements = commandDisplay.querySelectorAll('[data-stage-status="skipped"]');
      const hasSkippedCommand = Array.from(mutedElements).some(el => el.textContent === 'echo');
      expect(hasSkippedCommand).toBe(true);
    });

    it('shows the byte count after the pipe as an inlay hint', () => {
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

      const commandDisplay = screen.getByTestId('command-display');
      // Byte count should appear in the command display
      // FST-B-33: `|`, then the count (2,048 bytes is exactly 2 KB), then the next command.
      expect(commandDisplay.textContent).toContain('cat file.txt | 2 KB head');
      const counter = commandDisplay.querySelector<HTMLButtonElement>(
        'button[data-pipe-bytes="0"]',
      )!;
      expect(counter.textContent).toBe('2 KB');
      expect(counter.title).toBe('2,048 bytes · ~512 tokens');
      // No doubled pipes.
      expect(commandDisplay.textContent!.match(/\|/g)).toHaveLength(1);
    });

    it('rounds the inlay count with `~` and opens the inspector on click', () => {
      const stages: PipelineStage[] = [
        { command: 'rg foo', exitCode: 0, outputBytes: 2150, skipped: false, outputLines: 31 },
        { command: 'sort', exitCode: 0, outputBytes: 2150, skipped: false },
      ];
      render(() => (
        <RanCard
          command="rg foo | sort"
          pipelineStages={stages}
          exitCode={0}
          timestamp="10:30:00"
        />
      ));
      const commandDisplay = screen.getByTestId('command-display');
      expect(commandDisplay.textContent).toContain('rg foo | ~2.1 KB sort');
      const counter = commandDisplay.querySelector<HTMLButtonElement>(
        'button[data-pipe-bytes="0"]',
      )!;
      expect(counter.title).toBe('2,150 bytes · ~538 tokens · 31 lines');
      fireEvent.click(counter);
      const modal = screen.getByTestId('output-inspection-modal');
      expect(modal.textContent).toContain('2,150 bytes flowed through this pipe');
    });

    it('renders simple command without pipeline stages', () => {
      const stages: PipelineStage[] = [
        { command: 'ls', exitCode: 0, outputBytes: 100, skipped: false },
      ];

      render(() => (
        <RanCard command="ls" pipelineStages={stages} exitCode={0} timestamp="10:30:00" />
      ));

      // Should just render a normal command display, no pipeline
      const commandDisplay = screen.getByTestId('command-display');
      expect(commandDisplay).toBeTruthy();
      expect(commandDisplay.textContent).toContain('ls');
    });
  });

  describe('Output Display', () => {
    it('renders output when provided', () => {
      // Use template literal to properly create multi-line output
      const output = `hello
world`;

      render(() => (
        <RanCard command="echo hello" output={output} exitCode={0} timestamp="10:30:00" />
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
        <RanCard command="echo test" output={output} exitCode={0} timestamp="10:30:00" />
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

      render(() => <RanCard command="test" output={output} exitCode={1} timestamp="10:30:00" />);

      // The error line (line 1, 0-indexed) should have red styling
      const errorLine = screen.getByTestId('output-line-1');
      expect(errorLine.classList.contains('bg-red-950/20')).toBe(true);
    });

    it('shows expand button for long output', () => {
      // Create output with more than 10 lines
      const longOutput = Array.from({ length: 20 }, (_, i) => `Line ${i + 1}`).join('\n');

      render(() => (
        <RanCard command="cat large-file" output={longOutput} exitCode={0} timestamp="10:30:00" />
      ));

      const expandButton = screen.getByTestId('output-expand-button');
      expect(expandButton).toBeTruthy();
      expect(expandButton.textContent).toContain('Show more');
      expect(expandButton.textContent).toContain('10 more lines');
    });

    it('expands output when expand button clicked', async () => {
      const longOutput = Array.from({ length: 20 }, (_, i) => `Line ${i + 1}`).join('\n');

      render(() => (
        <RanCard command="cat large-file" output={longOutput} exitCode={0} timestamp="10:30:00" />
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
      expect(outputDisplay.textContent).toMatch(/\d+ B/);
      expect(outputDisplay.textContent).toContain('1 lines');
    });
  });

  describe('Running State', () => {
    it('shows pulsing dot when isRunning is true', () => {
      render(() => <RanCard command="npm test" isRunning={true} timestamp="10:30:00" />);

      const commandDisplay = screen.getByTestId('command-display');
      const pulsingDot = commandDisplay.querySelector('.animate-pulse.rounded-full');
      expect(pulsingDot).toBeTruthy();
    });

    it('shows stop button when running and onStop provided', () => {
      const onStop = vi.fn();

      render(() => (
        <RanCard command="npm test" isRunning={true} onStop={onStop} timestamp="10:30:00" />
      ));

      const stopButton = screen.getByTestId('stop-button');
      expect(stopButton).toBeTruthy();
      expect(stopButton.textContent).toContain('Stop');
    });

    it('calls onStop when stop button clicked', async () => {
      const onStop = vi.fn();

      render(() => (
        <RanCard command="npm test" isRunning={true} onStop={onStop} timestamp="10:30:00" />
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
    it('highlights command name with status color', () => {
      render(() => <RanCard command="npm install" exitCode={0} timestamp="10:30:00" />);

      const commandDisplay = screen.getByTestId('command-display');
      // Command name should be colored by exit status (green for success)
      const successElement = commandDisplay.querySelector('[data-stage-status="ok"]');
      expect(successElement).toBeTruthy();
      expect(successElement?.textContent).toBe('npm');
    });

    it('highlights flags with yellow', () => {
      render(() => <RanCard command="ls -la" timestamp="10:30:00" />);

      const commandDisplay = screen.getByTestId('command-display');
      const yellowElement = commandDisplay.querySelector('.text-cmd-flag');
      expect(yellowElement).toBeTruthy();
      expect(yellowElement?.textContent).toBe('-la');
    });

    it('highlights paths with blue', () => {
      render(() => <RanCard command="cat /etc/hosts" timestamp="10:30:00" />);

      const commandDisplay = screen.getByTestId('command-display');
      const blueElement = commandDisplay.querySelector('.text-cmd-path');
      expect(blueElement).toBeTruthy();
      expect(blueElement?.textContent).toBe('/etc/hosts');
    });

    it('highlights quoted strings with green', () => {
      render(() => <RanCard command='echo "hello world"' timestamp="10:30:00" />);

      const commandDisplay = screen.getByTestId('command-display');
      const greenElement = commandDisplay.querySelector('.text-cmd-string');
      expect(greenElement).toBeTruthy();
      expect(greenElement?.textContent).toContain('hello world');
    });

    it('shows $ prompt prefix', () => {
      render(() => <RanCard command="pwd" timestamp="10:30:00" />);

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

      render(() => <RanCard command="echo test" output="test" exitCode={0} timestamp="10:30:00" />);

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
      render(() => <RanCard command="test" timestamp="10:30:00" />);

      const card = screen.getByTestId('activity-card');
      expect(card.tagName).toBe('ARTICLE');
      expect(card.getAttribute('data-card-type')).toBe('ran');
    });

    it('command display has monospace font', () => {
      render(() => <RanCard command="test" timestamp="10:30:00" />);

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
          <RanCard command="npm test" isRunning={true} onStop={onStop} timestamp="10:30:00" />
        </div>
      ));

      const stopButton = screen.getByTestId('stop-button');
      await fireEvent.click(stopButton);

      expect(onStop).toHaveBeenCalledTimes(1);
      expect(onCardClick).toHaveBeenCalledTimes(0);
    });
  });
});
