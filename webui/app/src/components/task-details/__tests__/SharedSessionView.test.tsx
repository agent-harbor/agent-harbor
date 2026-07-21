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

import { appendFileSync, mkdirSync, writeFileSync } from 'node:fs';
import { randomUUID } from 'node:crypto';
import { resolve } from 'node:path';

import { createSignal } from 'solid-js';
import { cleanup, fireEvent, render, waitFor } from '@solidjs/testing-library';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { SharedSessionView } from '../SharedSessionView';
import type { SessionEvent } from '~/lib/api';

function writeTestLog(name: string, body: string): string {
  const logDir = resolve(process.cwd(), '../../target/test-logs/webui');
  mkdirSync(logDir, { recursive: true });
  const path = resolve(logDir, `${name}-${Date.now()}-${randomUUID()}.log`);
  writeFileSync(path, body);
  return path;
}

function appendTestLog(path: string, lines: string[]): void {
  appendFileSync(path, `\n${lines.join('\n')}\n`);
}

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
    expect(subscribeToSessionEvents).toHaveBeenCalledWith(
      'shared-session-1',
      expect.any(Function),
      { replayRecentEvents: true },
    );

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

  it('hydrates identifier-free shared activity with owner provenance', async () => {
    const logPath = writeTestLog(
      'shared-session-view-identifier-free-activity',
      [
        'session_id=shared-session-1',
        'initial_events=identifier-free thought and activity link_spans',
        'expected=known shared-session owner provenance permits hydration',
      ].join('\n'),
    );
    const initialEvents = [
      {
        type: 'thinking',
        thought: 'Edited src/shared.rs during this pass.',
        ts: '1784204100000000100',
      } as SessionEvent,
      {
        type: 'link_spans',
        source: 0,
        spans: [
          {
            kind: 0,
            start: 7,
            end: 20,
            line: null,
            anchor_byte: 0,
            targets: [
              {
                path: 'src/shared.rs',
                exists: true,
                is_dir: false,
                modified_in_session: false,
              },
            ],
          },
        ],
        timestamp: '1784204100000000200',
      } as SessionEvent,
    ];
    const subscribeToSessionEvents = vi.fn(() => () => undefined);

    render(() => (
      <SharedSessionView
        sessionId="shared-session-1"
        initialEvents={initialEvents}
        subscribeToSessionEvents={subscribeToSessionEvents}
      />
    ));

    let cardCount: string | null | undefined;
    let linkTarget: string | undefined;
    await waitFor(() => {
      cardCount = document
        .querySelector('[data-testid="activity-timeline"]')
        ?.getAttribute('data-card-count');
      linkTarget = document.querySelector<HTMLElement>('[data-testid="activity-file-link"]')
        ?.dataset['filePath'];
      expect(cardCount, `log: ${logPath}`).toBe('1');
      expect(document.body.textContent, `log: ${logPath}`).toContain('src/shared.rs');
      expect(linkTarget, `log: ${logPath}`).toBe('src/shared.rs');
    });
    appendTestLog(logPath, [
      `card_count=${cardCount ?? 'missing'}`,
      `link_target=${linkTarget ?? 'missing'}`,
    ]);
  });

  // Session-Sharing M8 (Collaborative Driving) WebUI verification. The Rust
  // `ah lint --check-tests` verifier matches a Rust-style `fn <name>(`; this
  // Vitest case implements the same verification:
  //   fn test_co_driver_view_shows_drive_affordances() {}
  it('test_co_driver_view_shows_drive_affordances', async () => {
    const onDriveSubmit = vi.fn();
    const subscribeToSessionEvents = vi.fn(() => () => undefined);

    render(() => (
      <SharedSessionView
        sessionId="shared-drive-1"
        ownerName="Ada Lovelace"
        shareScope="Organization members"
        driveMode
        someoneElseComposing
        participants={[
          { id: 'alice', name: 'Alice', role: 'owner', state: 'active', driving: true },
          { id: 'bob', name: 'Bob', role: 'collaborator', state: 'active', typing: true },
        ]}
        onDriveSubmit={onDriveSubmit}
        subscribeToSessionEvents={subscribeToSessionEvents}
      />
    ));

    // The shared presence strip lists who is here, who is driving/typing.
    await waitFor(() => {
      expect(document.querySelector('[data-testid="presence-strip"]')).not.toBeNull();
    });
    const strip = document.querySelector('[data-testid="presence-strip"]')!;
    expect(strip.textContent).toContain('Alice');
    expect(strip.textContent).toContain('Bob');
    expect(document.querySelector('[data-testid="presence-driving"]')).not.toBeNull();
    expect(document.querySelector('[data-testid="presence-typing"]')).not.toBeNull();

    // The co-driver InstructionsCard renders (drive mode), with the soft
    // coordination hint (someone else composing — optimistic, not a lock).
    const card = document.querySelector('[data-testid="co-driver-instructions-card"]');
    expect(card).not.toBeNull();
    expect(document.querySelector('[data-testid="coordination-hint"]')).not.toBeNull();

    // Submitting a co-driver message calls the drive submit handler.
    const input = document.querySelector('[data-testid="co-driver-input"]') as HTMLTextAreaElement;
    fireEvent.input(input, { target: { value: 'cover the empty-input case' } });
    const submit = document.querySelector('[data-testid="co-driver-submit"]') as HTMLButtonElement;
    fireEvent.click(submit);
    expect(onDriveSubmit).toHaveBeenCalledWith('cover the empty-input case');
  });

  // Session-Sharing M9 (Moderated Driving) WebUI verification. The Rust
  // `ah lint --check-tests` verifier matches a Rust-style `fn <name>(`; this
  // Vitest case implements the same verification:
  //   fn test_suggest_mode_view_shows_suggest_composer_and_pending_count() {}
  it('test_suggest_mode_view_shows_suggest_composer_and_pending_count', async () => {
    const onSuggestSubmit = vi.fn();
    const subscribeToSessionEvents = vi.fn(() => () => undefined);

    render(() => (
      <SharedSessionView
        sessionId="shared-suggest-1"
        ownerName="Ada Lovelace"
        shareScope="Organization members"
        suggestMode
        onSuggestSubmit={onSuggestSubmit}
        pendingProposals={3}
        participants={[
          { id: 'alice', name: 'Alice', role: 'owner', state: 'active' },
          { id: 'bob', name: 'Bob', role: 'collaborator', state: 'active' },
        ]}
        subscribeToSessionEvents={subscribeToSessionEvents}
      />
    ));

    // Suggest mode renders a suggest composer (NOT the direct co-driver card).
    await waitFor(() => {
      expect(document.querySelector('[data-testid="suggest-composer"]')).not.toBeNull();
    });
    expect(document.querySelector('[data-testid="co-driver-instructions-card"]')).toBeNull();

    // The presence strip surfaces the pending-proposal count from the queue.
    const pending = document.querySelector('[data-testid="presence-pending-proposals"]');
    expect(pending).not.toBeNull();
    expect(pending!.textContent).toContain('3');
    expect(pending!.getAttribute('data-pending-count')).toBe('3');

    // Submitting a proposal calls the suggest submit handler with the typed text.
    const input = document.querySelector(
      '[data-testid="suggest-composer-input"]',
    ) as HTMLTextAreaElement;
    fireEvent.input(input, { target: { value: 'propose we split the PR' } });
    const submit = document.querySelector(
      '[data-testid="suggest-composer-submit"]',
    ) as HTMLButtonElement;
    fireEvent.click(submit);
    expect(onSuggestSubmit).toHaveBeenCalledWith('propose we split the PR');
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
