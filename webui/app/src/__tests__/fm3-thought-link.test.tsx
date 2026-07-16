/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Session-Viewer-UI-Extensions Follow-ups FM3 — WebUI production agent-thought
 * link emission. This renders the REAL activity timeline
 * (`ActivityTimeline` → `ThoughtCard` → `LinkifiedText`) driven by the
 * production-shaped `SessionEvent` stream the executor now emits in `ah serve`:
 * a `thinking` event immediately followed by an activity `link_spans`
 * source-map event (`SessionEvent::LinkSpans`, `source: SPAN_ACTIVITY`) whose
 * char offsets correlate to the cited path inside the thought text.
 *
 * The Rust side (`crates/ah-rest-server/src/executor.rs`
 * `test_ah_serve_emits_link_spans_for_agent_thought_text`) proves the executor
 * emits exactly this event from a real workspace with no hand-injection; this
 * test proves the WebUI, fed that production-shaped event, renders the path as a
 * clickable link on the thought card via the M6 client with NO client change.
 *
 * See specs/Public/Session-Viewer-UI-Extensions-Followups.milestones.org (FM3).
 */

import { describe, it, expect, afterEach } from 'vitest';
import { render, screen, cleanup } from '@solidjs/testing-library';

import { ActivityTimeline } from '../components/task-details/ActivityTimeline';
import type { SessionEvent } from '../lib/api';

afterEach(cleanup);

/** A subscriber that never emits — the test drives the timeline via initialEvents. */
const noopSubscribe = () => () => {};

/** Build a `thinking` activity event in the shape the WebUI consumes. */
function thinkingEvent(sessionId: string, thought: string): SessionEvent {
  return { type: 'thinking', sessionId, thought, ts: '2026-07-15T10:00:00Z' } as SessionEvent;
}

/**
 * Build a real-wire-shape `link_spans` activity source-map event (snake_case
 * fields, exactly as the Rust `SessionEvent::LinkSpans` serializes and the
 * executor's thought-link resolver emits). One span over `[start, end)` of the
 * preceding thought text.
 */
function linkSpansEvent(
  spans: Array<{ start: number; end: number; targets: Array<{ path: string }> }>,
): SessionEvent {
  return {
    type: 'link_spans',
    source: 0,
    timestamp: 1_752_566_400_000,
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
        modified_in_session: false,
        line: null,
        col: null,
      })),
    })),
  } as unknown as SessionEvent;
}

describe('FM3 WebUI production agent-thought link emission', () => {
  it('e2e_webui_thought_text_path_is_clickable_in_production_path', async () => {
    const sessionId = 'session-fm3-thought';
    // The exact thought text the agent produced; the executor resolved
    // "src/lib.rs" against the workspace and emitted a span over its offsets.
    const thought = 'Looking at src/lib.rs — see https://example.com and pass --verbose next.';
    const pathStart = thought.indexOf('src/lib.rs');
    const pathEnd = pathStart + 'src/lib.rs'.length;

    render(() => (
      <ActivityTimeline
        sessionId={sessionId}
        subscribeToSessionEvents={noopSubscribe}
        // Production emission ordering: the thought event, then its link spans.
        initialEvents={[
          thinkingEvent(sessionId, thought),
          linkSpansEvent([{ start: pathStart, end: pathEnd, targets: [{ path: 'src/lib.rs' }] }]),
        ]}
      />
    ));

    // The cited path renders as a clickable file link on the thought card.
    const links = await screen.findAllByTestId('activity-file-link');
    expect(links).toHaveLength(1);
    expect(links[0]!.textContent).toBe('src/lib.rs');
    expect(links[0]!.getAttribute('data-file-path')).toBe('src/lib.rs');

    // The rest of the thought text remains, and the URL/flag are NOT links.
    const content = screen.getByTestId('thought-content');
    expect(content.textContent).toContain('https://example.com');
    expect(content.textContent).toContain('--verbose');
    expect(links[0]!.textContent).not.toContain('example.com');
    expect(links[0]!.textContent).not.toContain('--verbose');
  });
});
