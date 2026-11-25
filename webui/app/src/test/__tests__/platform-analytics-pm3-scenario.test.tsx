/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Platform-Analytics PM3 — per-user prompt-feed scenario, gating and no-scoring
 * tests.
 *
 * Rendered through the prompt-feed section the way the global Analytics route
 * does (`buildPromptFeedView` → `<PromptFeedSection>`), gated on the `promptFeed`
 * platform capability AND the per-org review policy (`canReviewPromptFeed`):
 *
 *   - `test_prompt_feed_store_single_user_prominence` (rendered twin of the pure
 *     store test): the reviewed user's authored messages render prominently with
 *     agent output as secondary context, and each item links into its session
 *     timeline + Task Details.
 *   - `test_prompt_feed_no_automated_scoring`: the rendered feed surfaces NO
 *     automated prompt-quality verdict/score anywhere.
 *   - `test_prompt_feed_access_control`: the feed is gated to authorized roles /
 *     the review policy (rendered for an admin, ABSENT for an unauthorized
 *     viewer) AND absent in open-source deployments (capability false).
 *
 * Rendering runs in jsdom via @solidjs/testing-library, per
 * `docs/contributors/Designing-Automated-Tests.md`. The only mocked seams are
 * the platform capability + viewer identity and the feed payload (the network
 * boundary).
 */

import { describe, it, expect, afterEach } from 'vitest';
import { render, screen, cleanup } from '@solidjs/testing-library';
import { Show, createMemo } from 'solid-js';
import type { OrgRole, PromptFeedPayload } from '@agent-harbor/rest-client';
import {
  buildPromptFeedView,
  canReviewPromptFeed,
} from '@agent-harbor/webui-shared/viewmodel/prompt-feed-view-vm';
import { PromptFeedSection } from '@agent-harbor/webui-shared/components/analytics/PromptFeedSection';

afterEach(cleanup);

const PAYLOAD: PromptFeedPayload = {
  userId: 'u-alice',
  items: [
    {
      id: 'm-1',
      authorUserId: 'u-alice',
      authorDisplayName: 'Alice',
      kind: 'task_prompt',
      text: 'Implement the login page.',
      authoredAt: '2026-06-01T09:00:00Z',
      sessionId: 'sess-1',
      taskId: 'task-1',
      projectId: 'proj-web',
      agent: 'claude-code',
      model: 'claude-opus',
      context: [{ kind: 'agent_response', summary: 'Agent: created LoginPage.tsx.' }],
    },
    {
      id: 'm-2',
      authorUserId: 'u-alice',
      authorDisplayName: 'Alice',
      kind: 'feedback_response',
      text: 'Yes, use the dark theme.',
      authoredAt: '2026-06-02T11:00:00Z',
      sessionId: 'sess-2',
      taskId: 'task-2',
      projectId: 'proj-cli',
      agent: 'codex',
      model: 'gpt-4o',
      context: [],
    },
  ],
  reviewPolicy: {
    reviewedUserId: 'u-alice',
    allowedReviewerRoles: ['admin', 'owner'],
    allowedReviewerUserIds: ['u-manager'],
  },
};

/**
 * Harness mirroring the route's data flow: the `promptFeed` capability gate, the
 * viewer identity + roles evaluated against the review policy, and the injected
 * payload. The section renders only when the capability is enabled AND the
 * viewer is authorized.
 */
function Harness(props: {
  promptFeedEnabled: boolean;
  viewer?: { userId: string; roles: OrgRole[] };
  payload?: PromptFeedPayload;
}) {
  const view = createMemo(() => {
    if (!props.promptFeedEnabled || !props.payload || !props.viewer) return undefined;
    if (!canReviewPromptFeed(props.viewer, props.payload.reviewPolicy)) return undefined;
    return buildPromptFeedView(props.payload);
  });
  return (
    <div data-testid="analytics-root">
      <Show when={props.promptFeedEnabled && view()}>
        <PromptFeedSection view={view()!} />
      </Show>
    </div>
  );
}

describe('test_prompt_feed_store_single_user_prominence', () => {
  it('renders the reviewed user’s messages prominently with agent output secondary + link targets', async () => {
    render(() => (
      <Harness
        promptFeedEnabled={true}
        viewer={{ userId: 'u-admin', roles: ['admin'] }}
        payload={PAYLOAD}
      />
    ));

    expect(await screen.findByTestId('prompt-feed')).toBeTruthy();

    // Two authored items, newest-first (m-2 then m-1).
    const items = screen.getAllByTestId('prompt-feed-item');
    expect(items.map(i => i.getAttribute('data-item-id'))).toEqual(['m-2', 'm-1']);

    // The authored text renders in full (primary weight).
    const texts = screen.getAllByTestId('prompt-feed-item-text').map(t => t.textContent);
    expect(texts).toContain('Implement the login page.');
    expect(texts).toContain('Yes, use the dark theme.');

    // Agent output renders as secondary context beneath the message.
    const context = screen.getAllByTestId('prompt-feed-item-context');
    expect(context.length).toBe(1); // only m-1 has context
    expect(context[0]!.textContent).toContain('Agent: created LoginPage.tsx.');

    // Each item links into its session timeline + Task Details.
    const sessionLinks = screen.getAllByTestId('prompt-feed-item-session-link');
    const taskLinks = screen.getAllByTestId('prompt-feed-item-task-link');
    expect(sessionLinks.map(a => a.getAttribute('href'))).toEqual([
      '/analytics/sessions/sess-2',
      '/analytics/sessions/sess-1',
    ]);
    expect(taskLinks.map(a => a.getAttribute('href'))).toEqual(['/tasks/task-2', '/tasks/task-1']);
  });
});

describe('test_prompt_feed_no_automated_scoring', () => {
  it('renders no automated prompt-quality verdict/score anywhere in the feed', async () => {
    render(() => (
      <Harness
        promptFeedEnabled={true}
        viewer={{ userId: 'u-admin', roles: ['admin'] }}
        payload={PAYLOAD}
      />
    ));

    const feed = await screen.findByTestId('prompt-feed');
    const text = (feed.textContent ?? '').toLowerCase();
    // No scoring vocabulary is surfaced — the feed is raw material only.
    for (const forbidden of ['score', 'rating', 'verdict', 'quality score', 'grade', 'out of']) {
      expect(text).not.toContain(forbidden);
    }
    // And there is no element marked as a score/verdict.
    expect(screen.queryByTestId('prompt-feed-score')).toBeNull();
    expect(screen.queryByTestId('prompt-feed-verdict')).toBeNull();
  });
});

describe('test_prompt_feed_access_control', () => {
  it('renders the feed for an authorized admin reviewer', async () => {
    render(() => (
      <Harness
        promptFeedEnabled={true}
        viewer={{ userId: 'u-admin', roles: ['admin'] }}
        payload={PAYLOAD}
      />
    ));
    expect(await screen.findByTestId('prompt-feed')).toBeTruthy();
    expect(screen.getAllByTestId('prompt-feed-item')).toHaveLength(2);
  });

  it('renders the feed for the reviewed user’s manager per the review policy', async () => {
    render(() => (
      <Harness
        promptFeedEnabled={true}
        viewer={{ userId: 'u-manager', roles: ['viewer'] }}
        payload={PAYLOAD}
      />
    ));
    expect(await screen.findByTestId('prompt-feed')).toBeTruthy();
  });

  it('omits the feed for an unauthorized viewer (role-gating enforced)', () => {
    render(() => (
      <Harness
        promptFeedEnabled={true}
        viewer={{ userId: 'u-random', roles: ['viewer'] }}
        payload={PAYLOAD}
      />
    ));
    // The analytics root renders, but the feed does NOT (unauthorized viewer).
    expect(screen.getByTestId('analytics-root')).toBeTruthy();
    expect(screen.queryByTestId('prompt-feed')).toBeNull();
    expect(screen.queryByTestId('prompt-feed-item')).toBeNull();
  });

  it('omits the feed in open-source deployments (capability false)', () => {
    // OSS deployment: `promptFeed` capability false (PlatformContext default),
    // payload absent — the feed is never built or rendered.
    render(() => <Harness promptFeedEnabled={false} />);
    expect(screen.getByTestId('analytics-root')).toBeTruthy();
    expect(screen.queryByTestId('prompt-feed')).toBeNull();
  });
});
