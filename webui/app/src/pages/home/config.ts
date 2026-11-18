/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The home page's open choices (specs/WebUI-PRD.md § Home: the Conversation
 * Page). Each answers an open question of the 2026-11-18 Manager UX spec with
 * its recommended option, kept in one place so a different ruling is a
 * one-line change.
 */

/**
 * Q17: the conversation page is `/` and the dashboard moves to `/dashboard`
 * (WHOME-AREQ1). Until the page is ready it lives at `/home` and `/` stays the
 * dashboard. Flipping this changes where the page's own links point; the
 * route files must follow: `routes/(app)/index.tsx` (and `index.csr.tsx`,
 * `index.ssr.tsx`) render the home page, and `routes/(app)/dashboard.tsx`
 * renders the dashboard instead of re-exporting `index`.
 */
export const HOME_IS_ROOT = false;

/** Where the conversation page lives. */
export const HOME_PATH = HOME_IS_ROOT ? '/' : '/home';

/** The sidebar's full-screen mode: the existing dashboard (WHOME-AREQ3). */
export const DASHBOARD_PATH = '/dashboard';

/** A Manager conversation's page under the home layout (TDP-AREQ17). */
export const conversationPath = (id: string) => `/c/${encodeURIComponent(id)}`;

/**
 * Where a message typed in the new-conversation input goes when the operator
 * forced no mode (WHOME-AREQ4/5). The conversation-kind router (CKR) is not
 * built yet, so "auto" sends to a Manager conversation, the router's own
 * fallback (Q16).
 */
export const DEFAULT_SEND_TO = 'auto' as const;

/**
 * How many initiatives the tree shows before "Show all": a workspace can have
 * hundreds (every milestones plan is one until plans name an `:initiative:`),
 * and the full-screen dashboard is the place for all of them (WHOME-AREQ3).
 */
export const INITIATIVES_SHOWN = 12;

/** Q18 (a): History is a collapsed group at the bottom of the tree. */
export const HISTORY_IN_TREE = true;

/** How often the tree and an open conversation are re-read until a stream exists. */
export const HOME_POLL_MS = 5_000;
