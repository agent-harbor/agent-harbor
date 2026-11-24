/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Session-Viewer-UI-Extensions FM4 — WebUI xterm.js terminal-buffer
 * click-to-open-file (the M8 deferral).
 *
 * This renders the REAL {@link TerminalPanel} driven by production-shaped inputs:
 * the raw PTY byte stream a WebUI-viewed session relays over the terminal
 * WebSocket, plus the `source=terminal` `SessionEvent::LinkSpans` the executor
 * emits over `/events` (proven emitted by the Rust test
 * `test_terminal_link_spans_emitted_for_webui_session`). The spans are threaded
 * through the SAME `normalizeLinkSpans` path the route uses, the panel registers
 * the clickable xterm range mapped onto the grid by `anchor_byte`, and
 * activating it drives the REAL M6 sidebar-open path (`createFileLinkOpener` →
 * `FileDiff`). No client-side path detection, nothing hand-injected beyond the
 * production wire frames.
 *
 * xterm.js is mocked (jsdom has no canvas), so the mock captures the registered
 * link provider and models the cursor advancing per newline; the byte→line
 * mapping logic itself is covered directly in
 * `webui/shared/src/lib/terminal-links.test.ts`. Form: a vitest render/
 * interaction test paired with the Rust emission test (no full Playwright run,
 * per the under-load guidance); together they cover emission → overlay → click →
 * sidebar end to end.
 */

import { afterEach, describe, expect, it, vi } from 'vitest';
import { cleanup, render, screen, waitFor } from '@solidjs/testing-library';
import { createSignal, Show } from 'solid-js';

import { normalizeLinkSpans } from '@agent-harbor/webui-shared/lib/linkify';
import type { LinkTargetWire } from '@agent-harbor/rest-client';

import { TerminalPanel, type TerminalSocket } from '../components/task-details/TerminalPanel';
import { FileDiff } from '@agent-harbor/webui-shared/components/task-details/FileDiff';
import { OpenedFileReadonly } from '../components/task-details/OpenedFileReadonly';
import { createFileLinkOpener, type OpenedReadonlyFile } from '../lib/file-link-opener';
import type { ModifiedFile } from '@agent-harbor/webui-shared/components/task-details/file-types';
import type { LinkTarget } from '@agent-harbor/webui-shared/lib/hit-test';

interface CapturedLink {
  range: { start: { x: number; y: number }; end: { x: number; y: number } };
  text: string;
  activate(event: MouseEvent, text: string): void;
}
interface CapturedProvider {
  provideLinks(
    bufferLineNumber: number,
    callback: (links: CapturedLink[] | undefined) => void,
  ): void;
}

// A mock xterm terminal: captures the link provider and models the cursor
// advancing one buffer row per newline written (append-only, no wrap).
const xtermState = vi.hoisted(() => ({
  provider: null as CapturedProvider | null,
  bufferLine: 0,
}));

vi.mock('@xterm/xterm', () => ({
  Terminal: class {
    buffer = {
      active: {
        baseY: 0,
        get cursorY() {
          return xtermState.bufferLine;
        },
      },
    };
    write(data: string | Uint8Array, cb?: () => void) {
      const bytes = typeof data === 'string' ? new TextEncoder().encode(data) : data;
      for (const b of bytes) if (b === 0x0a) xtermState.bufferLine += 1;
      cb?.();
    }
    onData() {}
    resize() {}
    loadAddon() {}
    open() {}
    dispose() {}
    registerLinkProvider(provider: CapturedProvider) {
      xtermState.provider = provider;
      return { dispose() {} };
    }
  },
}));
vi.mock('@xterm/addon-fit', () => ({
  FitAddon: class {
    activate() {}
    dispose() {}
    fit() {}
  },
}));
vi.mock('@xterm/xterm/css/xterm.css', () => ({}));

afterEach(() => {
  cleanup();
  xtermState.provider = null;
  xtermState.bufferLine = 0;
});

/** A controllable fake terminal WebSocket. */
class FakeTerminalSocket implements TerminalSocket {
  private handlers: Record<string, Array<(event: { data: string }) => void>> = {};
  send(): void {}
  close(): void {}
  addEventListener(type: string, handler: (event: { data: string }) => void): void {
    (this.handlers[type] ??= []).push(handler);
  }
  emitMessage(data: string): void {
    (this.handlers['message'] ?? []).forEach(h => h({ data }));
  }
}

function target(path: string, modified: boolean): LinkTargetWire {
  return {
    path,
    exists: true,
    is_dir: false,
    modified_in_session: modified,
    line: null,
    col: null,
  };
}

describe('FM4 WebUI terminal click-to-open-file', () => {
  it('e2e_webui_terminal_path_click_opens_sidebar', async () => {
    const sessionId = 'session-terminal-link';

    // The exact PTY bytes the agent's terminal relays. The cited path is on the
    // SECOND line so its `anchor_byte` (past the first line) is non-trivial.
    const firstLine = 'Building project...\n';
    const secondLine = 'Compiling src/lib.rs now\n';
    const secondContent = secondLine.replace(/\n$/, '');
    const pathStart = secondContent.indexOf('src/lib.rs');
    const pathEnd = pathStart + 'src/lib.rs'.length;

    // The production-shaped `source=terminal` LinkSpans event the executor emits,
    // threaded through the route's `normalizeLinkSpans` (snake_case wire → panel
    // spans). `anchor_byte` is the byte offset of the second line's first byte.
    const spans = normalizeLinkSpans([
      {
        kind: 1, // SPAN_TERMINAL
        start: pathStart,
        end: pathEnd,
        line: 1,
        anchor_byte: firstLine.length,
        targets: [target('src/lib.rs', true)],
      },
    ]);

    const modifiedFiles: ModifiedFile[] = [
      { path: 'src/lib.rs', status: 'modified', linesAdded: 2, linesRemoved: 0 },
    ];
    const diffSessionFile = vi.fn().mockResolvedValue({
      diff: '--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1 +1 @@\n-old\n+opened-from-terminal',
    });

    let socket: FakeTerminalSocket | null = null;

    function Harness() {
      const [openedReadonly, setOpenedReadonly] = createSignal<OpenedReadonlyFile | null>(null);
      const [diffContent, setDiffContent] = createSignal('');

      // Mirrors the route's `handleFileClick` → `requestSessionFileDiff` path.
      const openDiff = (path: string) => {
        const file = modifiedFiles.find(f => f.path === path);
        if (file) {
          void diffSessionFile(sessionId, path).then((r: { diff: string }) =>
            setDiffContent(r.diff),
          );
        }
      };

      // The REAL M6 sidebar-open handler the terminal overlay reuses.
      const onOpenFileLink = createFileLinkOpener({
        getSessionId: () => sessionId,
        getSnapshotId: () => undefined,
        isModified: (t: LinkTarget) =>
          t.modifiedInSession === true || modifiedFiles.some(f => f.path === t.path),
        openDiff,
        setReadonly: setOpenedReadonly,
        describeError: (_e, fallback) => fallback,
        api: {} as never,
      });

      return (
        <div>
          <TerminalPanel
            sessionId={sessionId}
            wsUrl={`ws://localhost/api/v1/sessions/${sessionId}/terminal`}
            readOnly={false}
            initialCols={80}
            initialRows={24}
            spans={spans}
            onOpenFileLink={onOpenFileLink}
            createSocket={() => {
              socket = new FakeTerminalSocket();
              return socket;
            }}
          />
          <FileDiff
            file={modifiedFiles[0]!}
            index={0}
            totalFiles={1}
            onNavigate={() => {}}
            diffContent={diffContent()}
          />
          <Show when={openedReadonly()}>
            {opened => (
              <OpenedFileReadonly opened={opened()} onClose={() => setOpenedReadonly(null)} />
            )}
          </Show>
        </div>
      );
    }

    render(() => <Harness />);

    // Wait for the panel's async mount (dynamic xterm import) to register the
    // link provider and build the socket.
    await waitFor(() => {
      expect(xtermState.provider).not.toBeNull();
      expect(socket).not.toBeNull();
    });

    // Relay the two PTY lines exactly as the terminal WebSocket delivers them.
    const toBase64 = (s: string) => btoa(s);
    socket!.emitMessage(JSON.stringify({ type: 'pty', data: toBase64(firstLine) }));
    socket!.emitMessage(JSON.stringify({ type: 'pty', data: toBase64(secondLine) }));

    // xterm asks the provider for links on the second buffer line (1-based ⇒ 2).
    let links: CapturedLink[] | undefined;
    xtermState.provider!.provideLinks(2, provided => {
      links = provided;
    });
    expect(links, 'a clickable link is registered on the second terminal line').toHaveLength(1);
    const link = links![0]!;
    // 0-based `[start, end)` columns become 1-based inclusive xterm range cells,
    // anchored (by anchor_byte) to buffer line 2.
    expect(link.range).toEqual({
      start: { x: pathStart + 1, y: 2 },
      end: { x: pathEnd, y: 2 },
    });
    expect(link.text).toBe('src/lib.rs');

    // Activating the terminal link opens the modified file's diff in the sidebar
    // via the M6 path — nothing else was clicked.
    link.activate(new MouseEvent('click'), 'src/lib.rs');
    await waitFor(() => expect(diffSessionFile).toHaveBeenCalledWith(sessionId, 'src/lib.rs'));
    await waitFor(() => expect(document.body.textContent).toContain('opened-from-terminal'));
    expect(screen.queryByTestId('opened-file-readonly')).toBeNull();
  });
});
