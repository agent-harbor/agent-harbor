/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Per-user prompt-feed ViewModel (Platform-Analytics PM3).
 *
 * Derives the per-user *prompt feed* section of the global Analytics screen —
 * a single user's authored content (task prompts, follow-up instructions,
 * feedback responses) across ALL their sessions/tasks, for human review of
 * prompting quality. The reviewed user's messages are the PRIMARY material
 * (full text, primary visual weight); surrounding agent responses/activity are
 * carried as SECONDARY, de-emphasized context. There is deliberately NO
 * automated prompt-quality scoring — the feed is raw material for human
 * judgment only (PM3 deliverable), so no verdict/score is derived here or
 * exposed on any view type.
 *
 * Like the PM2 `commercial-analytics-view-vm` this is gated behind a platform
 * capability (`promptFeed`) and, additionally, a per-viewer access decision
 * against the per-org review policy. Both the capability gate and the access
 * decision are pure functions here so they are unit-testable and so the whole
 * derivation is absent — and the payload is never fetched — in open-source
 * deployments.
 *
 * **Key Principle** (matching the OSS `analytics-view-vm` and PM2): this
 * ViewModel exposes semantic state (the ordered feed, its link targets, the
 * available filter facets) with no framework/presentation dependencies and does
 * NO fetching — the payload is injected so the derivation stays pure.
 */

import { modelLabel } from '../lib/model-display-name.js';
import type {
  OrgRole,
  PromptFeedAuthoredKind,
  PromptFeedContextEntry,
  PromptFeedItem,
  PromptFeedPayload,
  PromptFeedReviewPolicy,
} from '@agent-harbor/rest-client';

export type {
  OrgRole,
  PromptFeedAuthoredKind,
  PromptFeedContextEntry,
  PromptFeedItem,
  PromptFeedPayload,
  PromptFeedReviewPolicy,
} from '@agent-harbor/rest-client';

// ---------------------------------------------------------------------------
// Link targets — how a feed item is explored.
// ---------------------------------------------------------------------------

/**
 * The router paths a feed item links into: its session activity timeline and
 * its Task Details page. Mirrors the app's route conventions (the Session
 * Analytics session view at `/analytics/sessions/:id` and Task Details at
 * `/tasks/:id`), matching `task-health-chips-vm`'s deep-link intents.
 */
export interface PromptFeedItemLinks {
  /** The session activity timeline route (`/analytics/sessions/:sessionId`). */
  sessionTimelineRoute: string;
  /** The Task Details route (`/tasks/:taskId`). */
  taskDetailsRoute: string;
}

/** Build the session activity timeline route for a session id. */
export function sessionTimelineRoute(sessionId: string): string {
  return `/analytics/sessions/${encodeURIComponent(sessionId)}`;
}

/** Build the Task Details route for a task id. */
export function taskDetailsRoute(taskId: string): string {
  return `/tasks/${encodeURIComponent(taskId)}`;
}

// ---------------------------------------------------------------------------
// Derived views (semantic state consumed by the View layer).
// ---------------------------------------------------------------------------

/**
 * A fully-derived feed item: the reviewed user's authored message (PRIMARY),
 * its secondary context, and its link targets.
 *
 * There is intentionally NO score/verdict/rating field — the feed presents raw
 * material for human judgment only.
 */
export interface PromptFeedItemView {
  id: string;
  authorUserId: string;
  authorDisplayName: string;
  kind: PromptFeedAuthoredKind;
  /** The FULL authored text (primary, never truncated by the projection). */
  text: string;
  authoredAt: string;
  sessionId: string;
  taskId: string;
  projectId?: string;
  agent?: string;
  model?: string;
  /** Secondary, de-emphasized agent activity beneath the authored message. */
  context: PromptFeedContextEntry[];
  /** Where this item links into for exploration. */
  links: PromptFeedItemLinks;
}

/** One value of a filter facet with a stable label (id === label unless the
 * payload carried a friendlier display value). */
export interface FeedFacetValue {
  value: string;
  label: string;
}

/** The filter facets a reviewer can narrow the feed by (project, agent/model).
 * Derived from the items in scope so the UI only offers present values. */
export interface PromptFeedFacets {
  projects: FeedFacetValue[];
  agents: FeedFacetValue[];
  models: FeedFacetValue[];
}

/** Active feed filters. All fields optional; an absent field does not filter. */
export interface PromptFeedFilter {
  projectId?: string;
  agent?: string;
  model?: string;
  /** Inclusive lower bound (ISO 8601) on `authoredAt`. */
  fromTs?: string;
  /** Inclusive upper bound (ISO 8601) on `authoredAt`. */
  toTs?: string;
}

/** The fully-derived prompt-feed view scoped to one user. */
export interface PromptFeedView {
  /** The reviewed user. */
  userId: string;
  /** The authored messages, newest first (agent context de-emphasized within
   * each item). */
  items: PromptFeedItemView[];
  /** Filter facets present in the scoped items. */
  facets: PromptFeedFacets;
}

function displayName(userId: string, name?: string): string {
  return name && name.length > 0 ? name : userId;
}

/** Descending ISO-timestamp comparison with a stable id tiebreak so equal
 * timestamps order deterministically. */
function byNewest(a: PromptFeedItemView, b: PromptFeedItemView): number {
  if (a.authoredAt > b.authoredAt) return -1;
  if (a.authoredAt < b.authoredAt) return 1;
  return a.id < b.id ? -1 : a.id > b.id ? 1 : 0;
}

function dedupeFacet(values: FeedFacetValue[]): FeedFacetValue[] {
  const seen = new Map<string, FeedFacetValue>();
  for (const v of values) if (!seen.has(v.value)) seen.set(v.value, v);
  return [...seen.values()].sort((a, b) => (a.label < b.label ? -1 : a.label > b.label ? 1 : 0));
}

/**
 * Build the prompt-feed view from the payload, scoped to ONE user.
 *
 * Only messages whose `authorUserId` matches the payload's `userId` are
 * included — the feed is a single-user projection, never a mix of authors.
 * Items are ordered newest-first (primary authored message; secondary agent
 * context preserved within each item). Filter facets are derived from the
 * in-scope items. No scoring is computed.
 *
 * Pure — no fetching, no framework deps. Callers gate the *invocation* on the
 * `promptFeed` capability and {@link canReviewPromptFeed} so the whole
 * derivation is absent in open-source deployments and for unauthorized viewers.
 */
export function buildPromptFeedView(payload: PromptFeedPayload): PromptFeedView {
  // Single-user filter: keep only the reviewed user's authored messages.
  const authored: PromptFeedItem[] = payload.items.filter(i => i.authorUserId === payload.userId);

  const items: PromptFeedItemView[] = authored
    .map(i => {
      const view: PromptFeedItemView = {
        id: i.id,
        authorUserId: i.authorUserId,
        authorDisplayName: displayName(i.authorUserId, i.authorDisplayName),
        kind: i.kind,
        text: i.text,
        authoredAt: i.authoredAt,
        sessionId: i.sessionId,
        taskId: i.taskId,
        // Secondary context is preserved verbatim (de-emphasized in the view).
        context: i.context,
        links: {
          sessionTimelineRoute: sessionTimelineRoute(i.sessionId),
          taskDetailsRoute: taskDetailsRoute(i.taskId),
        },
      };
      // Only attach optional facets when present (exactOptionalPropertyTypes).
      if (i.projectId !== undefined) view.projectId = i.projectId;
      if (i.agent !== undefined) view.agent = i.agent;
      if (i.model !== undefined) view.model = i.model;
      return view;
    })
    .sort(byNewest);

  const facets: PromptFeedFacets = {
    projects: dedupeFacet(
      items.filter(i => i.projectId).map(i => ({ value: i.projectId!, label: i.projectId! })),
    ),
    agents: dedupeFacet(
      items.filter(i => i.agent).map(i => ({ value: i.agent!, label: i.agent! })),
    ),
    models: dedupeFacet(
      items.filter(i => i.model).map(i => ({ value: i.model!, label: modelLabel(i.model) })),
    ),
  };

  return { userId: payload.userId, items, facets };
}

/**
 * Apply the active filters (project, agent/model, time range) to a derived
 * view, returning the matching items. Pure; preserves the newest-first order.
 */
export function filterPromptFeed(
  view: PromptFeedView,
  filter: PromptFeedFilter,
): PromptFeedItemView[] {
  return view.items.filter(i => {
    if (filter.projectId !== undefined && i.projectId !== filter.projectId) return false;
    if (filter.agent !== undefined && i.agent !== filter.agent) return false;
    if (filter.model !== undefined && i.model !== filter.model) return false;
    if (filter.fromTs !== undefined && i.authoredAt < filter.fromTs) return false;
    if (filter.toTs !== undefined && i.authoredAt > filter.toTs) return false;
    return true;
  });
}

// ---------------------------------------------------------------------------
// Access control — who may review whom.
// ---------------------------------------------------------------------------

/** The viewing user's identity + roles, as needed to evaluate the review
 * policy. Sourced from the platform user/session; never a token claim the
 * client can forge (the server is the authoritative enforcer). */
export interface PromptFeedViewer {
  /** The viewing user's id. */
  userId: string;
  /** The viewing user's org roles. */
  roles: OrgRole[];
}

/**
 * Decide whether `viewer` may review the prompt feed governed by `policy`.
 *
 * Access is granted when EITHER:
 *   - the viewer holds one of the policy's `allowedReviewerRoles` (org/team
 *     admin), OR
 *   - the viewer's id is in the policy's `allowedReviewerUserIds` (the reviewed
 *     user's direct manager).
 *
 * A user reviewing their own feed is NOT implicitly authorized — self-review is
 * only allowed if the policy explicitly grants it. Pure — the caller
 * additionally requires the `promptFeed` capability, so the feed is absent in
 * open-source deployments regardless of this decision.
 */
export function canReviewPromptFeed(
  viewer: PromptFeedViewer,
  policy: PromptFeedReviewPolicy,
): boolean {
  const roleAllowed = viewer.roles.some(r => policy.allowedReviewerRoles.includes(r));
  const userAllowed = policy.allowedReviewerUserIds.includes(viewer.userId);
  return roleAllowed || userAllowed;
}
