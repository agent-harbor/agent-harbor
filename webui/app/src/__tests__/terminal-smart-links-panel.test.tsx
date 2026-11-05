/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The terminal panel's smart links (specs/WebUI-Terminal-Links.md
 * TLINK-AREQ3 to TLINK-AREQ6 and TLINK-AREQ8).
 *
 * Renders the real {@link TerminalPanel} with the real
 * {@link TerminalLinkResolver}, fed the production frames of the terminal
 * WebSocket.
 *
 * Mocks, and why:
 * - xterm.js is mocked because jsdom has no canvas or layout. The mock keeps
 *   what was written as text rows (the shared buffer model, so the resolver
 *   reads the same cells xterm.js would), captures the registered link
 *   provider, records every byte written, and forwards keydown on its input
 *   textarea to the `onData` handler, as xterm.js does, so a key that reaches
 *   xterm.js is a key sent to the agent.
 * - The terminal WebSocket is a fake that records what the panel sends.
 * - The resolver's network calls are injected functions; the real endpoints
 *   are exercised by the real-daemon Playwright test.
 */

import { afterEach, describe, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen, waitFor } from '@solidjs/testing-library';

import { modelBuffer } from '@agent-harbor/webui-shared/lib/__fixtures__/model-terminal-buffer';
import type { LinkTarget } from '@agent-harbor/webui-shared/lib/hit-test';
import { SessionLinkDirectory } from '@agent-harbor/webui-shared/lib/session-link-directory';

import { TerminalPanel, type TerminalSocket } from '../components/task-details/TerminalPanel';
import { TerminalLinkResolver } from '../lib/terminal-smart-links';

interface CapturedLink {
  range: { start: { x: number; y: number }; end: { x: number; y: number } };
  text: string;
  activate(event: MouseEvent, text: string): void;
  hover?(event: MouseEvent, text: string): void;
  leave?(event: MouseEvent, text: string): void;
}
interface CapturedProvider {
  provideLinks(line: number, callback: (links: CapturedLink[] | undefined) => void): void;
}

const xtermState = vi.hoisted(() => ({
  provider: null as CapturedProvider | null,
  text: '',
  written: [] as number[],
  onData: null as ((data: string) => void) | null,
  focused: 0,
}));

vi.mock('@xterm/xterm', () => ({
  Terminal: class {
    rows = 24;
    get buffer() {
      const lines = xtermState.text.split('\n').map(line => line.replace(/\r/g, ''));
      return {
        active: Object.assign(modelBuffer(lines.map(text => ({ text, cols: 80 }))), {
          baseY: 0,
          cursorY: lines.length - 1,
          viewportY: 0,
        }),
      };
    }
    write(data: string | Uint8Array, cb?: () => void) {
      const bytes = typeof data === 'string' ? new TextEncoder().encode(data) : data;
      xtermState.written.push(...bytes);
      xtermState.text += new TextDecoder().decode(bytes);
      cb?.();
    }
    onData(handler: (data: string) => void) {
      xtermState.onData = handler;
    }
    focus() {
      xtermState.focused += 1;
    }
    resize() {}
    loadAddon() {}
    open(container: HTMLElement) {
      const input = document.createElement('textarea');
      input.className = 'xterm-helper-textarea';
      input.addEventListener('keydown', event => {
        const key =
          event.key.length === 1 && event.ctrlKey
            ? String.fromCharCode(event.key.toUpperCase().charCodeAt(0) - 64)
            : event.key;
        xtermState.onData?.(key);
      });
      container.appendChild(input);
    }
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
  },
}));
vi.mock('@xterm/xterm/css/xterm.css', () => ({}));

afterEach(() => {
  cleanup();
  xtermState.provider = null;
  xtermState.text = '';
  xtermState.written = [];
  xtermState.onData = null;
  xtermState.focused = 0;
});

class FakeTerminalSocket implements TerminalSocket {
  sent: string[] = [];
  private handlers: Record<string, Array<(event: { data: string }) => void>> = {};
  send(data: string): void {
    this.sent.push(data);
  }
  close(): void {}
  addEventListener(type: string, handler: (event: { data: string }) => void): void {
    (this.handlers[type] ??= []).push(handler);
  }
  emit(frame: Record<string, unknown>): void {
    (this.handlers['message'] ?? []).forEach(handler => handler({ data: JSON.stringify(frame) }));
  }
}

const VIEWED = '0f5c77d1-0000-4000-8000-00000000000a';
const OTHER = '6c1e2a4f-0000-4000-8000-00000000000b';

function resolverFor(workspace: Record<string, LinkTarget[]>): TerminalLinkResolver {
  const directory = new SessionLinkDirectory([
    { id: VIEWED },
    { id: OTHER, label: 'webui-term@agent-upgrades' },
  ]);
  return new TerminalLinkResolver({
    viewedSessionId: () => VIEWED,
    canResolvePaths: () => true,
    snapshotId: () => undefined,
    directory: () => directory,
    refreshDirectory: async () => directory,
    lookupSession: async () => null,
    resolvePath: async (_id, request) => workspace[request.token] ?? [],
    fileExists: async () => false,
  });
}

function bytesOf(text: string): string {
  return btoa(String.fromCharCode(...new TextEncoder().encode(text)));
}

interface Mounted {
  socket: FakeTerminalSocket;
  onOpenFileLink: ReturnType<typeof vi.fn>;
  onOpenSession: ReturnType<typeof vi.fn>;
  onWarmSession: ReturnType<typeof vi.fn>;
  onOpenUrl: ReturnType<typeof vi.fn>;
}

async function mount(
  output: string,
  options: { readOnly?: boolean; workspace?: Record<string, LinkTarget[]> } = {},
): Promise<Mounted> {
  let socket: FakeTerminalSocket | null = null;
  const handlers = {
    onOpenFileLink: vi.fn(),
    onOpenSession: vi.fn(),
    onWarmSession: vi.fn(),
    onOpenUrl: vi.fn(),
  };
  render(() => (
    <TerminalPanel
      sessionId={VIEWED}
      wsUrl={`ws://localhost/api/v1/sessions/${VIEWED}/terminal`}
      readOnly={options.readOnly ?? false}
      linkResolver={resolverFor(
        options.workspace ?? { 'src/lib.rs': [{ path: 'src/lib.rs', exists: true }] },
      )}
      createSocket={() => {
        socket = new FakeTerminalSocket();
        return socket;
      }}
      {...handlers}
    />
  ));
  await waitFor(() => {
    expect(xtermState.provider).not.toBeNull();
    expect(socket).not.toBeNull();
  });
  socket!.emit({ type: 'pty', data: bytesOf(output) });
  return { socket: socket!, ...handlers };
}

function linksOn(line: number): Promise<CapturedLink[]> {
  return new Promise(resolve =>
    xtermState.provider!.provideLinks(line, links => resolve(links ?? [])),
  );
}

describe('TLINK-AREQ3 and TLINK-AREQ4: following and hovering', () => {
  it('tlink_areq4_hover_names_the_action', async () => {
    const mounted = await mount('first line\r\nsee src/lib.rs:3 and 6c1e2a4f\r\n');
    const links = await linksOn(2);
    expect(links.map(link => [link.text, link.range])).toEqual([
      ['src/lib.rs:3', { start: { x: 5, y: 2 }, end: { x: 16, y: 2 } }],
      ['6c1e2a4f', { start: { x: 22, y: 2 }, end: { x: 29, y: 2 } }],
    ]);
    const [file, session] = links;
    file!.hover!(new MouseEvent('mousemove', { clientX: 40, clientY: 30 }), file!.text);
    expect((await screen.findByTestId('terminal-link-tooltip')).textContent).toBe(
      'Open src/lib.rs:3 in the sidebar',
    );
    file!.leave!(new MouseEvent('mouseleave'), file!.text);
    await waitFor(() => expect(screen.queryByTestId('terminal-link-tooltip')).toBeNull());

    // Hovering a session warms it; following it switches.
    session!.hover!(new MouseEvent('mousemove'), session!.text);
    expect(mounted.onWarmSession).toHaveBeenCalledWith(OTHER);
    expect(screen.getByTestId('terminal-link-tooltip').textContent).toBe(
      'Switch to session webui-term@agent-upgrades (6c1e2a4f)',
    );
    session!.activate(new MouseEvent('click'), session!.text);
    expect(mounted.onOpenSession).toHaveBeenCalledWith(OTHER);

    file!.activate(new MouseEvent('click'), file!.text);
    expect(mounted.onOpenFileLink).toHaveBeenCalledWith({
      path: 'src/lib.rs',
      exists: true,
      line: 3,
    });
  });

  it('tlink_areq3_url_opens_in_a_new_tab', async () => {
    const mounted = await mount('docs: https://xtermjs.org/docs/\r\n');
    const [url] = await linksOn(1);
    url!.activate(new MouseEvent('click'), url!.text);
    expect(mounted.onOpenUrl).toHaveBeenCalledWith('https://xtermjs.org/docs/');
  });

  it('tlink_areq3_ambiguous_path_opens_a_choice', async () => {
    const mounted = await mount('see lib.rs\r\n', {
      workspace: {
        'lib.rs': [
          { path: 'src/lib.rs', exists: true },
          { path: 'tests/lib.rs', exists: true },
        ],
      },
    });
    const [link] = await linksOn(1);
    link!.activate(new MouseEvent('click', { clientX: 10, clientY: 10 }), link!.text);
    const items = await screen.findAllByTestId('terminal-links-menu-item');
    expect(items.map(item => item.textContent)).toEqual([
      expect.stringContaining('src/lib.rs'),
      expect.stringContaining('tests/lib.rs'),
    ]);
    fireEvent.click(items[1]!);
    expect(mounted.onOpenFileLink).toHaveBeenCalledWith({ path: 'tests/lib.rs', exists: true });
    expect(screen.queryByTestId('terminal-links-menu')).toBeNull();
  });
});

describe('TLINK-AREQ5: the keyboard', () => {
  it('tlink_areq5_keyboard_link_list', async () => {
    const mounted = await mount('see src/lib.rs\r\nthen 6c1e2a4f\r\nplain words\r\n');
    const input = document.querySelector<HTMLTextAreaElement>('.xterm-helper-textarea')!;
    const sentBefore = mounted.socket.sent.length;

    fireEvent.keyDown(input, { key: 'L', ctrlKey: true, shiftKey: true });
    const items = await screen.findAllByTestId('terminal-links-menu-item');
    expect(items.map(item => item.querySelector('span')?.textContent)).toEqual([
      'src/lib.rs',
      '6c1e2a4f',
    ]);
    // The chord never reached xterm.js, so nothing went to the agent.
    expect(mounted.socket.sent.length).toBe(sentBefore);
    expect(document.activeElement).toBe(items[0]);

    fireEvent.keyDown(items[0]!, { key: 'ArrowDown' });
    expect(document.activeElement).toBe(items[1]);
    fireEvent.click(items[1]!);
    expect(mounted.onOpenSession).toHaveBeenCalledWith(OTHER);

    // Escape closes and gives the terminal its focus back.
    fireEvent.click(screen.getByTestId('terminal-links-button'));
    const menu = await screen.findByTestId('terminal-links-menu');
    const focusedBefore = xtermState.focused;
    fireEvent.keyDown(menu, { key: 'Escape' });
    await waitFor(() => expect(screen.queryByTestId('terminal-links-menu')).toBeNull());
    expect(xtermState.focused).toBeGreaterThan(focusedBefore);

    // Ctrl+L without Shift is still the agent's.
    fireEvent.keyDown(input, { key: 'l', ctrlKey: true });
    expect(mounted.socket.sent.length).toBe(sentBefore + 1);
  });
});

describe('TLINK-AREQ6: read-only viewers', () => {
  it('tlink_areq6_read_only_terminal_links', async () => {
    const mounted = await mount('ask 6c1e2a4f about src/lib.rs\r\n', { readOnly: true });
    const links = await linksOn(1);
    expect(links.map(link => link.text)).toEqual(['6c1e2a4f', 'src/lib.rs']);
    links[0]!.activate(new MouseEvent('click'), links[0]!.text);
    links[1]!.activate(new MouseEvent('click'), links[1]!.text);
    expect(mounted.onOpenSession).toHaveBeenCalledWith(OTHER);
    expect(mounted.onOpenFileLink).toHaveBeenCalled();
    expect(mounted.socket.sent).toEqual([]);
  });
});

describe('TLINK-AREQ8: the byte stream', () => {
  it('tlink_areq8_bytes_written_unchanged', async () => {
    const output =
      '\x1b[1mBold\x1b[0m src/lib.rs \x1b]8;;https://x.dev\x07x\x1b]8;;\x07 6c1e2a4f ✓\r\n';
    await mount(output);
    await linksOn(1);
    expect(new TextDecoder().decode(new Uint8Array(xtermState.written))).toBe(output);
  });
});
