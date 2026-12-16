/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Public telemetry badge settings ViewModel (Public-Telemetry-Badges M5).
 *
 * Derives Settings → Public Badge from the user's badge settings document
 * (`telemetry-badge-client.ts`, `specs/Public-Telemetry-Badges.md`
 * § "Privacy & Opt-In Controls", § "Configuration Schema", § "HTTP Endpoints
 * & Caching Contract"):
 *
 * - the editable {@link TelemetryBadgeDraft} and the full `PUT` body built
 *   from it (the `PUT` replaces the whole configuration, so every field is
 *   always sent);
 * - the README embed snippet ({@link buildEmbedSnippet}), byte-for-byte the
 *   text `ah profile badge --snippet` prints;
 * - the live preview image paths of the SAVED configuration;
 * - each organization's status in the draft (included, hidden by the user,
 *   opted out by the organization) and the hide/show toggle;
 * - a readable message for a failed read or save, carrying the server's own
 *   explanation (a malformed handle, a handle another user holds).
 *
 * **Key Principle**: no framework, browser or styling dependency. Everything
 * here is plain data in and plain data out, so it is unit-tested without
 * rendering and any frontend can reuse it.
 */

import type {
  BadgeTheme,
  BadgeWindow,
  TelemetryBadgeConfig,
  TelemetryBadgeConfigResponse,
  TelemetryBadgeOrganization,
  TelemetryBadgeVisibility,
} from '../services/telemetry-badge-client.js';

import { format, t } from '../l10n';

// =============================================================================
// Choices and labels
// =============================================================================

/** The rolling windows, in the order the selector lists them. */
export const BADGE_WINDOWS: readonly BadgeWindow[] = ['7d', '30d', '90d'];

/** The badge themes, in the order the selector lists them. */
export const BADGE_THEMES: readonly BadgeTheme[] = ['dark', 'light'];

/** Human label for a window; an unknown window shows its id. */
export function windowLabel(window: BadgeWindow | string): string {
  switch (window) {
    case '7d':
      return format(t`Last 7 days`);
    case '30d':
      return format(t`Last 30 days`);
    case '90d':
      return format(t`Last 90 days`);
    default:
      return window;
  }
}

/** Human label for a theme; an unknown theme shows its id. */
export function themeLabel(theme: BadgeTheme | string): string {
  switch (theme) {
    case 'dark':
      return format(t({ ctx: 'badge theme' })`Dark`);
    case 'light':
      return format(t({ ctx: 'badge theme' })`Light`);
    default:
      return theme;
  }
}

/** One category opt-in of the visibility form. */
export interface VisibilityCategory {
  key: keyof TelemetryBadgeVisibility;
  label: string;
  /** A condition the category depends on, shown beside it. */
  note?: string;
}

/**
 * The nine category opt-ins, in badge order. The token split is shown only
 * when token totals are on too, because the split sums to the total it would
 * otherwise reveal (§ "Privacy & Redaction Rules", item 2). The labels and the
 * note are getters, formatted in the current locale when read.
 */
export const VISIBILITY_CATEGORIES: readonly VisibilityCategory[] = [
  {
    key: 'expose_project_and_repo_counts',
    get label() {
      return format(t`Project & repository counts`);
    },
  },
  {
    key: 'expose_token_counts',
    get label() {
      return format(t`LLM token totals`);
    },
  },
  {
    key: 'expose_token_breakdown',
    get label() {
      return format(t`Token cached/input/output split`);
    },
    get note() {
      return format(t`Shown only when LLM token totals are also on.`);
    },
  },
  {
    key: 'expose_agent_families',
    get label() {
      return format(t`Agent families`);
    },
  },
  {
    key: 'expose_autonomous_sessions',
    get label() {
      return format(t`Autonomous sessions`);
    },
  },
  {
    key: 'expose_prevented_halts',
    get label() {
      return format(t`Anti-halting recoveries`);
    },
  },
  {
    key: 'expose_deep_research',
    get label() {
      return format(t`Deep research`);
    },
  },
  {
    key: 'expose_git_throughput',
    get label() {
      return format(t`Git throughput`);
    },
  },
  {
    key: 'expose_codebase_totals',
    get label() {
      return format(t`Tracked code & tests`);
    },
  },
];

// =============================================================================
// Draft
// =============================================================================

/**
 * The editable form state. It is the configuration with the handle as the
 * text of its input (`''` meaning none).
 */
export interface TelemetryBadgeDraft {
  enabled: boolean;
  handle: string;
  default_window: BadgeWindow;
  default_theme: BadgeTheme;
  require_forge_verified_commits: boolean;
  visibility: TelemetryBadgeVisibility;
  hidden_org_ids: string[];
}

/** Every category hidden: the default of a user who never saved. */
export function defaultVisibility(): TelemetryBadgeVisibility {
  return {
    expose_project_and_repo_counts: false,
    expose_token_counts: false,
    expose_token_breakdown: false,
    expose_agent_families: false,
    expose_autonomous_sessions: false,
    expose_prevented_halts: false,
    expose_deep_research: false,
    expose_git_throughput: false,
    expose_codebase_totals: false,
  };
}

/** The form state of a stored configuration (or of a settings response). */
export function draftFromConfig(config: TelemetryBadgeConfig): TelemetryBadgeDraft {
  return {
    enabled: config.enabled,
    handle: config.handle ?? '',
    default_window: config.default_window,
    default_theme: config.default_theme,
    require_forge_verified_commits: config.require_forge_verified_commits,
    // Copy the flags one by one: a response's extra keys never reach the body,
    // and a flag an older server omits reads as hidden.
    visibility: Object.fromEntries(
      VISIBILITY_CATEGORIES.map(({ key }) => [key, config.visibility?.[key] === true]),
    ) as unknown as TelemetryBadgeVisibility,
    hidden_org_ids: [...(config.hidden_org_ids ?? [])],
  };
}

/**
 * The full `PUT` body of a draft. The server replaces the whole configuration
 * and gives an absent field its default, so every field is sent. A blank
 * handle is sent as `null` (none); the server trims and lowercases the rest.
 */
export function draftToConfig(draft: TelemetryBadgeDraft): TelemetryBadgeConfig {
  const handle = draft.handle.trim();
  return {
    enabled: draft.enabled,
    handle: handle.length > 0 ? handle : null,
    default_window: draft.default_window,
    default_theme: draft.default_theme,
    require_forge_verified_commits: draft.require_forge_verified_commits,
    visibility: { ...draft.visibility },
    hidden_org_ids: [...new Set(draft.hidden_org_ids)].sort(),
  };
}

/** `draft` with one category flag set. */
export function withVisibility(
  draft: TelemetryBadgeDraft,
  key: keyof TelemetryBadgeVisibility,
  value: boolean,
): TelemetryBadgeDraft {
  return { ...draft, visibility: { ...draft.visibility, [key]: value } };
}

// =============================================================================
// Embed snippet and preview
// =============================================================================

/**
 * `value` escaped for an XML/HTML attribute value: `&`, `<`, `>` and `"`.
 * https://www.w3.org/TR/xml/#syntax
 */
export function escapeXmlAttribute(value: string): string {
  return value
    .replace(/&/g, '&amp;')
    .replace(/</g, '&lt;')
    .replace(/>/g, '&gt;')
    .replace(/"/g, '&quot;');
}

/** The badge's absolute address: `<origin>/badges/users/<handle>/telemetry.svg`. */
export function badgeSvgUrl(origin: string, handle: string): string {
  return `${origin}/badges/users/${handle}/telemetry.svg`;
}

/**
 * The GitHub README `<picture>` snippet that embeds the badge in the reader's
 * colour scheme. Byte-for-byte the text `ah profile badge --snippet` prints:
 * four indented lines inside `<picture>`, joined by `\n`, no trailing newline.
 * Every attribute value is XML-escaped.
 */
export function buildEmbedSnippet(origin: string, handle: string): string {
  // Not localized: the snippet is published README content and must match
  // the CLI's output byte for byte, including the image's alt text.
  const url = badgeSvgUrl(origin, handle);
  const attr = escapeXmlAttribute;
  return [
    '<picture>',
    `  <source media="(prefers-color-scheme: dark)" srcset="${attr(`${url}?theme=dark`)}" />`,
    `  <source media="(prefers-color-scheme: light)" srcset="${attr(`${url}?theme=light`)}" />`,
    `  <img alt="${attr(`Agent Harbor telemetry for @${handle}`)}" src="${attr(url)}" />`,
    '</picture>',
  ].join('\n');
}

/**
 * The origin the snippet names: the server's public origin when it reports
 * one, else the origin the viewer reached the WebUI at.
 */
export function snippetOrigin(saved: TelemetryBadgeConfigResponse, fallbackOrigin: string): string {
  return saved.public_origin ?? fallbackOrigin;
}

/** The snippet of the SAVED configuration, or `null` when it has no handle. */
export function savedEmbedSnippet(
  saved: TelemetryBadgeConfigResponse,
  fallbackOrigin: string,
): string | null {
  if (!saved.handle) return null;
  return buildEmbedSnippet(snippetOrigin(saved, fallbackOrigin), saved.handle);
}

/**
 * The preview image path of one theme, relative to the WebUI's own origin.
 * `v=<revision>` is ignored by the server (unknown query parameters are) and
 * makes the browser fetch the badge again after each save.
 */
export function badgePreviewPath(
  handle: string,
  theme: BadgeTheme,
  window: BadgeWindow,
  revision: number,
): string {
  const query = new URLSearchParams({ theme, window, v: String(revision) });
  return `/badges/users/${encodeURIComponent(handle)}/telemetry.svg?${query.toString()}`;
}

/** The dark and light preview paths. */
export interface BadgePreviews {
  dark: string;
  light: string;
}

/**
 * The previews of the SAVED configuration, or `null` while it is disabled or
 * has no handle: the public route then serves only the "unavailable" card.
 */
export function savedBadgePreviews(saved: TelemetryBadgeConfigResponse): BadgePreviews | null {
  if (!saved.enabled || !saved.handle) return null;
  return {
    dark: badgePreviewPath(saved.handle, 'dark', saved.default_window, saved.revision),
    light: badgePreviewPath(saved.handle, 'light', saved.default_window, saved.revision),
  };
}

// =============================================================================
// Included organizations
// =============================================================================

/** Where an organization stands in the draft. */
export type OrgBadgeStatus = 'included' | 'hidden' | 'opted_out';

/** Human label for an organization status. */
export function orgStatusLabel(status: OrgBadgeStatus): string {
  switch (status) {
    case 'included':
      return format(t({ ctx: 'organization badge status' })`Included`);
    case 'hidden':
      return format(t({ ctx: 'organization badge status' })`Hidden`);
    case 'opted_out':
      return format(t`Opted out by the organization`);
  }
}

/** One row of the included-organizations list. */
export interface OrgBadgeRow {
  orgId: string;
  status: OrgBadgeStatus;
  /** What the row's button does. */
  action: 'hide' | 'show';
  /** False for an opted-out organization: the user can never show it. */
  actionEnabled: boolean;
  /**
   * The user is no longer a member of the organization; its sessions still
   * feed the badge unless hidden or opted out.
   */
  formerMember: boolean;
}

/**
 * The rows of the included-organizations list, with each status taken from
 * the DRAFT: an opted-out organization is "opted out" whatever the draft
 * says; otherwise it is hidden when the draft hides it, else included.
 */
export function organizationRows(
  organizations: readonly TelemetryBadgeOrganization[],
  draft: Pick<TelemetryBadgeDraft, 'hidden_org_ids'>,
): OrgBadgeRow[] {
  const hidden = new Set(draft.hidden_org_ids);
  return organizations.map(org => {
    const formerMember = org.former_member === true;
    if (org.opted_out) {
      return {
        orgId: org.org_id,
        status: 'opted_out',
        action: 'show',
        actionEnabled: false,
        formerMember,
      };
    }
    return hidden.has(org.org_id)
      ? { orgId: org.org_id, status: 'hidden', action: 'show', actionEnabled: true, formerMember }
      : {
          orgId: org.org_id,
          status: 'included',
          action: 'hide',
          actionEnabled: true,
          formerMember,
        };
  });
}

/**
 * `draft` with `orgId` hidden or shown. An opted-out organization cannot be
 * shown by the user, so the draft is returned unchanged for one.
 */
export function toggleHiddenOrg(
  draft: TelemetryBadgeDraft,
  organizations: readonly TelemetryBadgeOrganization[],
  orgId: string,
): TelemetryBadgeDraft {
  if (organizations.some(org => org.org_id === orgId && org.opted_out)) return draft;
  const hidden = draft.hidden_org_ids.includes(orgId)
    ? draft.hidden_org_ids.filter(id => id !== orgId)
    : [...draft.hidden_org_ids, orgId].sort();
  return { ...draft, hidden_org_ids: hidden };
}

// =============================================================================
// Errors
// =============================================================================

/** A readable failure of the settings read or save. */
export interface BadgeErrorView {
  /** HTTP status, or null for a transport failure. */
  status: number | null;
  title: string;
  message: string;
}

/**
 * The server's own explanation: the problem's `detail`, else its `title`,
 * else the error message. Read duck-typed, so an `ApiClientError` from any
 * copy of the REST client module is understood.
 */
function serverDetail(error: unknown): string | null {
  if (typeof error !== 'object' || error === null) return null;
  const apiError = (error as { apiError?: { detail?: unknown; title?: unknown } }).apiError;
  if (apiError && typeof apiError.detail === 'string' && apiError.detail.length > 0) {
    return apiError.detail;
  }
  if (apiError && typeof apiError.title === 'string' && apiError.title.length > 0) {
    return apiError.title;
  }
  const message = (error as { message?: unknown }).message;
  return typeof message === 'string' && message.length > 0 ? message : null;
}

function errorStatus(error: unknown): number | null {
  if (typeof error !== 'object' || error === null) return null;
  const status = (error as { status?: unknown }).status;
  return typeof status === 'number' ? status : null;
}

/**
 * Maps a failed read or save to a readable message. A refused save (400 for a
 * malformed handle or an enabled badge without one, 409 for a handle another
 * user holds) shows the server's explanation verbatim.
 */
export function describeBadgeError(error: unknown, operation: 'load' | 'save'): BadgeErrorView {
  const status = errorStatus(error);
  const title =
    operation === 'load'
      ? format(t`Could not load the badge settings`)
      : format(t`Could not save the badge settings`);
  if (status === 401) {
    return {
      status,
      title: format(t`Signed out`),
      message: format(t`Sign in again to manage your badge.`),
    };
  }
  if (status === 404 && operation === 'load') {
    return { status, title, message: format(t`This server does not serve telemetry badges.`) };
  }
  // The server's own explanation is shown as it is; only the fallback is ours.
  return {
    status,
    title,
    message: serverDetail(error) ?? format(t`The server could not be reached.`),
  };
}
