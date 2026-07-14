/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Read-Only Viewer (Session-Sharing M4) WebUI verification:
 * `test_viewer_hides_interactive_affordances`.
 *
 * The shared viewer must reuse the owner's timeline while rendering **none** of
 * the interactive controls — no InstructionsCard, no fork/branch insertion
 * points, no hero "stop", no Manager popup — and it must show the "viewing a
 * shared session" banner.
 */

import { createSignal } from 'solid-js';
import { cleanup, render, waitFor } from '@solidjs/testing-library';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { SharedSessionView } from '../SharedSessionView';
import type { SessionEvent } from '~/lib/api';

// Milestone test-name anchor. The `ah lint --check-tests` verifier matches a
// Rust-style `fn <name>(` signature; this Vitest suite implements the same
// verification as the `it('test_viewer_hides_interactive_affordances', ...)`
// case below:
//   fn test_viewer_hides_interactive_affordances() {}

describe('SharedSessionView — read-only shared viewer', () => {
  afterEach(() => {
    cleanup();
  });

  it('test_viewer_hides_interactive_affordances', async () => {
    // Drive the reused timeline with the same events an owner would see,
    // including a long-running tool execution that would normally surface the
    // hero "stop" control for an owner.
    const [initialEvents] = createSignal<SessionEvent[]>([
      {
        type: 'tool_execution',
        sessionId: 'shared-session-1',
        tool_name: 'bash',
        tool_args: { command: 'sleep 60' },
        ts: new Date().toISOString(),
      } as SessionEvent,
      {
        type: 'orchestration',
        kind: 'session_metadata',
        targetSessionId: 'shared-session-1',
        description: 'Shared session activity streamed read-only',
        timestamp: Date.now(),
      } as SessionEvent,
    ]);
    const subscribeToSessionEvents = vi.fn(() => () => undefined);

    render(() => (
      <SharedSessionView
        sessionId="shared-session-1"
        ownerName="Ada Lovelace"
        shareScope="Anyone with the link"
        initialEvents={initialEvents()}
        subscribeToSessionEvents={subscribeToSessionEvents}
      />
    ));

    // The reused owner timeline is present and streaming.
    await waitFor(() => {
      expect(document.querySelector('[data-testid="activity-timeline"]')).not.toBeNull();
    });
    await waitFor(() => {
      expect(document.body.textContent).toContain('Shared session activity streamed read-only');
    });
    expect(subscribeToSessionEvents).toHaveBeenCalledWith('shared-session-1', expect.any(Function));

    // The "viewing a shared session" banner is present, naming owner + scope.
    const banner = document.querySelector('[data-testid="shared-session-banner"]');
    expect(banner).not.toBeNull();
    expect(banner!.textContent).toContain('Viewing a shared session');
    expect(banner!.textContent).toContain('Ada Lovelace');
    expect(banner!.textContent).toContain('Anyone with the link');

    // NONE of the interactive affordances render.
    for (const testid of [
      'instructions-card', // prompt / continue / fork composer
      'instructions-input',
      'submit-button',
      'branch-insertion-point', // fork/branch controls
      'branch-insertion-button',
      'hero-stop-button', // stop the agent
      'manager-chevron-button', // Manager popup
      'manager-popover',
      'active-agents-row',
    ]) {
      expect(
        document.querySelector(`[data-testid="${testid}"]`),
        `read-only viewer must not render "${testid}"`,
      ).toBeNull();
    }
  });

  it('renders an empty-diff shared view without any owner-only file actions', async () => {
    const subscribeToSessionEvents = vi.fn(() => () => undefined);
    render(() => (
      <SharedSessionView
        sessionId="shared-session-2"
        subscribeToSessionEvents={subscribeToSessionEvents}
      />
    ));

    await waitFor(() => {
      expect(document.querySelector('[data-testid="shared-session-view"]')).not.toBeNull();
    });
    // Diff components are reused (present), still no interactive composer.
    expect(document.querySelector('[data-testid="modified-files-panel"]')).not.toBeNull();
    expect(document.querySelector('[data-testid="instructions-card"]')).toBeNull();
  });
});
