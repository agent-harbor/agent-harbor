/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Session-Viewer-UI-Extensions M6 — click-to-open-file in the WebUI diff
 * sidebar. These render the REAL activity timeline (`ActivityFeed` →
 * `ThoughtCard` → `LinkifiedText`) driven by real `link_spans` source-map
 * events, and the REAL sidebar open path (`createFileLinkOpener` +
 * `OpenedFileReadonly` + `FileDiff`) the Task Details route wires up. Nothing
 * here is a test-only reimplementation.
 *
 * See specs/Clickable-Identifiers.md and
 * milestones/Session-Viewer-UI-Extensions.milestones.org (M6).
 */

import { describe, it, expect, afterEach, vi } from 'vitest';
import { render, screen, fireEvent, cleanup, waitFor } from '@solidjs/testing-library';
import { createSignal, Show } from 'solid-js';

import { ActivityFeed } from '../components/task-details/ActivityFeed';
import { OpenedFileReadonly } from '../components/task-details/OpenedFileReadonly';
import { FileDiff } from '@agent-harbor/webui-shared/components/task-details/FileDiff';
import { LinkifiedText } from '@agent-harbor/webui-shared/components/task-details/LinkifiedText';
import { createFileLinkOpener, type OpenedReadonlyFile } from '../lib/file-link-opener';
import type { ModifiedFile } from '@agent-harbor/webui-shared/components/task-details/file-types';
import type { LinkTarget } from '@agent-harbor/webui-shared/lib/hit-test';
import type { SessionEvent } from '../lib/api';

afterEach(cleanup);

/** A subscriber that never emits — the tests drive the timeline via initialEvents. */
const noopSubscribe = () => () => {};

/** Build a `thinking` activity event in the shape the WebUI consumes. */
function thinkingEvent(sessionId: string, thought: string): SessionEvent {
  return { type: 'thinking', sessionId, thought, ts: '2026-07-14T10:00:00Z' } as SessionEvent;
}

/**
 * Build a real-wire-shape `link_spans` activity source-map event (snake_case
 * fields, exactly as the Rust `SessionEvent::LinkSpans` serializes). One span
 * per target list, over `[start, end)` of the preceding thought text.
 */
function linkSpansEvent(
  spans: Array<{
    start: number;
    end: number;
    targets: Array<{ path: string; modified_in_session?: boolean; line?: number | null }>;
  }>,
): SessionEvent {
  return {
    type: 'link_spans',
    source: 0,
    timestamp: 1_784_023_200_000,
    spans: spans.map(s => ({
      kind: 0,
      start: s.start,
      end: s.end,
      line: null,
      anchor_byte: 0,
      targets: s.targets.map(t => ({
        path: t.path,
        exists: true,
        is_dir: false,
        modified_in_session: t.modified_in_session ?? false,
        line: t.line ?? null,
        col: null,
      })),
    })),
  } as unknown as SessionEvent;
}

describe('M6 WebUI click-to-open-file', () => {
  it('test_webui_preserves_replayed_link_spans_until_recent_activity_hydrates', async () => {
    const sessionId = 'session-replayed-before-hydration';
    const thought = 'Reviewed src/foo.rs after reconnecting.';
    const pathStart = thought.indexOf('src/foo.rs');
    const pathEnd = pathStart + 'src/foo.rs'.length;

    render(() => (
      <ActivityFeed
        sessionId={sessionId}
        subscribeToSessionEvents={noopSubscribe}
        // SSE history can win the race with the REST recent-events response.
        initialEvents={[
          linkSpansEvent([{ start: pathStart, end: pathEnd, targets: [{ path: 'src/foo.rs' }] }]),
          thinkingEvent(sessionId, thought),
        ]}
      />
    ));

    const link = await screen.findByTestId('activity-file-link');
    expect(link.textContent).toBe('src/foo.rs');
    expect(link.getAttribute('data-file-path')).toBe('src/foo.rs');
  });

  it('test_webui_linkifies_detected_paths_in_activity_text', async () => {
    const sessionId = 'session-linkify';
    const thought = 'Patched src/foo.rs, see https://example.com and pass --verbose next.';
    const pathStart = thought.indexOf('src/foo.rs');
    const pathEnd = pathStart + 'src/foo.rs'.length;

    render(() => (
      <ActivityFeed
        sessionId={sessionId}
        subscribeToSessionEvents={noopSubscribe}
        initialEvents={[
          thinkingEvent(sessionId, thought),
          linkSpansEvent([{ start: pathStart, end: pathEnd, targets: [{ path: 'src/foo.rs' }] }]),
        ]}
      />
    ));

    const links = await screen.findAllByTestId('activity-file-link');
    // Exactly the resolved path is a link — the URL and the --flag are NOT.
    expect(links).toHaveLength(1);
    expect(links[0]!.textContent).toBe('src/foo.rs');
    expect(links[0]!.getAttribute('data-file-path')).toBe('src/foo.rs');

    // The whole thought text is still present (URL + flag render as plain text).
    const content = screen.getByTestId('thought-content');
    expect(content.textContent).toContain('https://example.com');
    expect(content.textContent).toContain('--verbose');
    // The URL/flag are not wrapped in a link button.
    for (const link of links) {
      expect(link.textContent).not.toContain('example.com');
      expect(link.textContent).not.toContain('--verbose');
    }
  });

  it('test_webui_file_link_opens_modified_file_diff_in_sidebar', async () => {
    const sessionId = 'session-modified';
    const thought = 'Edited src/foo.rs in this session.';
    const pathStart = thought.indexOf('src/foo.rs');
    const pathEnd = pathStart + 'src/foo.rs'.length;

    const modifiedFiles: ModifiedFile[] = [
      { path: 'src/foo.rs', status: 'modified', linesAdded: 3, linesRemoved: 1 },
    ];
    const diffSessionFile = vi.fn().mockResolvedValue({
      diff: '--- a/src/foo.rs\n+++ b/src/foo.rs\n@@ -1 +1 @@\n-old\n+new-line',
    });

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

      const openFileLink = createFileLinkOpener({
        getSessionId: () => sessionId,
        getSnapshotId: () => undefined,
        isModified: (target: LinkTarget) =>
          target.modifiedInSession === true || modifiedFiles.some(f => f.path === target.path),
        openDiff,
        setReadonly: setOpenedReadonly,
        describeError: (_e, fallback) => fallback,
        api: {} as never,
      });

      return (
        <div>
          <ActivityFeed
            sessionId={sessionId}
            subscribeToSessionEvents={noopSubscribe}
            onOpenFileLink={openFileLink}
            initialEvents={[
              thinkingEvent(sessionId, thought),
              linkSpansEvent([
                {
                  start: pathStart,
                  end: pathEnd,
                  targets: [{ path: 'src/foo.rs', modified_in_session: true }],
                },
              ]),
            ]}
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

    const link = await screen.findByTestId('activity-file-link');
    fireEvent.click(link);

    // The diff for the modified file is requested and shown in the sidebar,
    // and no read-only view is opened.
    await waitFor(() => expect(diffSessionFile).toHaveBeenCalledWith(sessionId, 'src/foo.rs'));
    await waitFor(() => expect(document.body.textContent).toContain('new-line'));
    expect(screen.queryByTestId('opened-file-readonly')).toBeNull();
  });

  it('test_webui_file_link_opens_unmodified_file_readonly', async () => {
    const sessionId = 'session-unmodified';
    const thought = 'Referenced lib/helper.rs for context.';
    const pathStart = thought.indexOf('lib/helper.rs');
    const pathEnd = pathStart + 'lib/helper.rs'.length;

    const fileText = 'pub fn help() -> u32 { 42 }\n';
    const api = {
      getSessionFileMetadata: vi.fn().mockResolvedValue({
        binary: false,
        contentType: 'text/x-rust',
        sizeBytes: fileText.length,
        snapshot: { id: 'snap-1' },
      }),
      readSessionFile: vi.fn().mockResolvedValue({
        // A Blob-like stand-in: jsdom's Blob does not implement async text().
        blob: { size: fileText.length, text: async () => fileText },
        contentType: 'text/x-rust',
        snapshotId: 'snap-1',
        contentLength: fileText.length,
      }),
    };

    function Harness() {
      const [openedReadonly, setOpenedReadonly] = createSignal<OpenedReadonlyFile | null>(null);
      const openDiff = vi.fn();

      const openFileLink = createFileLinkOpener({
        getSessionId: () => sessionId,
        getSnapshotId: () => undefined,
        // Unmodified: no modified files, target not modified-in-session.
        isModified: () => false,
        openDiff,
        setReadonly: setOpenedReadonly,
        describeError: (_e, fallback) => fallback,
        api: api as never,
      });

      return (
        <div>
          <ActivityFeed
            sessionId={sessionId}
            subscribeToSessionEvents={noopSubscribe}
            onOpenFileLink={openFileLink}
            initialEvents={[
              thinkingEvent(sessionId, thought),
              linkSpansEvent([
                { start: pathStart, end: pathEnd, targets: [{ path: 'lib/helper.rs' }] },
              ]),
            ]}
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

    const link = await screen.findByTestId('activity-file-link');
    fireEvent.click(link);

    // The unmodified file's content is fetched and shown read-only.
    await waitFor(() =>
      expect(api.readSessionFile).toHaveBeenCalledWith(
        sessionId,
        'lib/helper.rs',
        expect.objectContaining({ range: expect.any(String) }),
      ),
    );
    const panel = await screen.findByTestId('opened-file-readonly');
    expect(panel.getAttribute('data-file-path')).toBe('lib/helper.rs');
    const content = await screen.findByTestId('opened-file-readonly-content');
    expect(content.textContent).toContain('pub fn help()');
  });
});

describe('LinkifiedText web addresses', () => {
  it('opens an http(s) address in a new tab without a handle on this page', () => {
    const text = 'See https://example.com/rfc now';
    render(() => (
      <LinkifiedText text={text} urls={[{ start: 4, end: 27, url: 'https://example.com/rfc' }]} />
    ));
    const link = screen.getByTestId('activity-url-link') as HTMLAnchorElement;
    expect(link.textContent).toBe('https://example.com/rfc');
    expect(link.getAttribute('href')).toBe('https://example.com/rfc');
    expect(link.target).toBe('_blank');
    expect(link.rel).toBe('noopener noreferrer');
    expect(screen.getByTestId('linkified-text').textContent).toBe(text);
  });

  it('leaves a script address as plain text', () => {
    const text = 'javascript:alert(1)';
    render(() => <LinkifiedText text={text} urls={[{ start: 0, end: text.length, url: text }]} />);
    expect(screen.queryByTestId('activity-url-link')).toBeNull();
    expect(screen.getByTestId('linkified-text').textContent).toBe(text);
  });
});
