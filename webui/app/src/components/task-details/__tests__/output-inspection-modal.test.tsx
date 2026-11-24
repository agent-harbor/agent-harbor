/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The shared OutputInspectionModal (Agent-Activity-TUI-PRD "Output
 * Inspection Modal"; activity-feed-gui.md FST-B-29): it follows its `isOpen` prop
 * (it used to read it once, so RanCard's Inspect never opened it), and its
 * `bytes` mode shows binary as a hex viewer with an ASCII column. The shared
 * package's own vitest renders to strings (SSR), so this DOM test lives here.
 */

import { cleanup, fireEvent, render, screen } from '@solidjs/testing-library';
import { createSignal } from 'solid-js';
import { afterEach, describe, expect, it } from 'vitest';

import { OutputInspectionModal } from '@agent-harbor/webui-shared/components/task-details/OutputInspectionModal';
import { PipelineCommandDisplay } from '@agent-harbor/webui-shared/components/task-details/cards/CommandLine';

afterEach(cleanup);

describe('OutputInspectionModal', () => {
  it('opens and closes with its isOpen prop', () => {
    const [open, setOpen] = createSignal(false);
    render(() => (
      <OutputInspectionModal
        isOpen={open()}
        onClose={() => setOpen(false)}
        command="echo hi"
        lines={[{ content: 'hi', isStderr: false }]}
        totalBytes={3}
        exitCode={0}
      />
    ));
    expect(screen.queryByTestId('output-inspection-modal')).toBeNull();

    setOpen(true);
    const modal = screen.getByTestId('output-inspection-modal');
    expect(modal.getAttribute('role')).toBe('dialog');
    expect(screen.getByTestId('text-view').textContent).toContain('hi');

    setOpen(false);
    expect(screen.queryByTestId('output-inspection-modal')).toBeNull();

    // Escape (anywhere) asks to close; the prop then closes it.
    setOpen(true);
    fireEvent.keyDown(document, { key: 'Escape' });
    expect(open()).toBe(false);
    expect(screen.queryByTestId('output-inspection-modal')).toBeNull();
  });

  it('marks stderr lines with a gutter glyph, warnings apart from errors', () => {
    render(() => (
      <OutputInspectionModal
        isOpen
        onClose={() => {}}
        command="npm run build"
        lines={[
          { content: 'building', isStderr: false },
          { content: '[WARN] Large bundle size detected', isStderr: true },
          { content: 'npm WARN deprecated package@1.0.0', isStderr: true },
          { content: 'error TS2304: Cannot find name', isStderr: true },
        ]}
        totalBytes={80}
        exitCode={143}
      />
    ));
    const kinds = [0, 1, 2, 3].map(i =>
      screen.getByTestId(`output-line-${i}`).getAttribute('data-kind'),
    );
    expect(kinds).toEqual(['stdout', 'warning', 'warning', 'stderr']);
    expect(screen.getByTestId('output-line-3').textContent).toContain('!');
    expect(screen.getByTestId('output-line-1').textContent).toContain('▲');
    expect(screen.getByTestId('output-exit-chip').textContent).toBe('SIGTERM');
    expect(screen.getByText('1 stderr line')).toBeTruthy();
    expect(screen.getByText('2 warnings')).toBeTruthy();
  });

  it('shows binary bytes as hex with an ASCII column', () => {
    const bytes = new Uint8Array([0x1f, 0x8b, 0x08, 0x00, 0x41, 0x42, 0x43, 0x00, 0xff, 0x0a]);
    render(() => (
      <OutputInspectionModal
        isOpen
        onClose={() => {}}
        command="gzip -c a | base64"
        lines={[]}
        bytes={bytes}
        totalBytes={bytes.length}
        exitCode={null}
      />
    ));
    const modal = screen.getByTestId('output-inspection-modal');
    expect(modal.dataset['viewMode']).toBe('hex');
    const row = screen.getByTestId('hex-row-0');
    expect(row.textContent).toContain('00000000');
    expect(row.querySelector('[data-testid="hex-bytes"]')?.textContent).toContain(
      '1F 8B 08 00 41 42 43 00  FF 0A',
    );
    expect(row.querySelector('[data-testid="hex-ascii"]')?.textContent).toBe('....ABC...');
  });

  it('shows text bytes as text lines', () => {
    const bytes = new TextEncoder().encode('one\ntwo\n');
    render(() => (
      <OutputInspectionModal
        isOpen
        onClose={() => {}}
        command="printf"
        lines={[]}
        bytes={bytes}
        totalBytes={bytes.length}
        exitCode={0}
      />
    ));
    expect(screen.getByTestId('output-inspection-modal').dataset['viewMode']).toBe('text');
    expect(screen.getByTestId('output-line-0').textContent).toContain('one');
    expect(screen.getByTestId('output-line-1').textContent).toContain('two');
  });
});

describe('PipelineCommandDisplay (additive props)', () => {
  it('draws chains from the stages, with buttons for names and counters', () => {
    const opened: string[] = [];
    render(() => (
      <PipelineCommandDisplay
        command="tar -cf - src | wc -c && echo done"
        pipelineStages={[
          {
            command: 'tar -cf - src',
            op: null,
            exitCode: 0,
            outputBytes: 10240,
            skipped: false,
            outputBinary: true,
          },
          {
            command: 'wc -c',
            op: '|',
            exitCode: 1,
            outputBytes: 6,
            skipped: false,
            outputLines: 1,
          },
          { command: 'echo done', op: '&&', exitCode: null, outputBytes: 0, skipped: true },
        ]}
        exitCode={1}
        onCommandClick={i => opened.push(`stage ${i}`)}
        onBytesClick={i => opened.push(`pipe ${i}`)}
      />
    ));
    const line = screen.getByTestId('command-display');
    expect(line.textContent).toContain('tar -cf - src | 10 KB wc -c && echo done');
    const counter = line.querySelector<HTMLButtonElement>('button[data-pipe-bytes="0"]')!;
    expect(counter.hasAttribute('data-pipe-binary')).toBe(true);
    expect(counter.title).toContain('10,240 bytes');
    expect(counter.title).toContain('tokens');
    const failed = line.querySelector<HTMLButtonElement>('button[data-stage-status="failed"]')!;
    expect(failed.textContent).toBe('wc');
    expect(line.querySelector('[data-stage-status="skipped"]')?.textContent).toBe('echo');
    fireEvent.click(counter);
    fireEvent.click(failed);
    expect(opened).toEqual(['pipe 0', 'stage 1']);
  });
});
