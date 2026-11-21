/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * PROTOTYPE-ONLY (specs/Design-System/WebUI/feed-styles.md FST-34): the
 * component the task details page renders in place of its activity feed.
 * Only the Storybook stories `Prototypes/Feed Styles/In Page` set it, to show
 * an alternative feed style inside the real page; the app never provides it,
 * so the page renders the production `ActivityTimeline` unchanged.
 */

import { createContext, type Component } from 'solid-js';

import type { ReadOnlyActivityTimelineProps } from './ActivityTimeline';

/** Renders the feed with the page's own `ActivityTimeline` props (including `leading`). */
export type ActivityFeedOverride = Component<ReadOnlyActivityTimelineProps>;

export const ActivityFeedOverrideContext = createContext<ActivityFeedOverride | undefined>(
  undefined,
);
