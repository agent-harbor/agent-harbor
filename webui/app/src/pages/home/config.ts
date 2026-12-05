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
 * Where the new-conversation page lives: `/`, the page the app opens on; the
 * dashboard is `/dashboard` (Q17, WHOME-AREQ1). `/home` redirects here.
 */
export const HOME_PATH = '/';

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
 * and "Show all" lists them all (the widened sidebar shows them as cards).
 */
export const INITIATIVES_SHOWN = 12;

/** Q18 (a): History is a collapsed group at the bottom of the tree. */
export const HISTORY_IN_TREE = true;

/**
 * How often an open conversation is re-read until a stream exists. The
 * sidebar's tree no longer polls at this rate: its sessions follow the
 * session-lifecycle feed and the rest polls at `POLL_IDLE_MS` (OBS-M16).
 */
export const HOME_POLL_MS = 5_000;
