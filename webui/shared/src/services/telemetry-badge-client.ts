/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * REST client for the signed-in user's public telemetry badge settings
 * (`specs/Public-Telemetry-Badges.md` § "HTTP Endpoints & Caching Contract",
 * item 3):
 *
 * - `GET /api/v1/user/telemetry-badge-config` — the user's
 *   `TelemetryBadgeConfig` with its save `revision`, the included-organizations
 *   list and the server's public origin;
 * - `PUT /api/v1/user/telemetry-badge-config` — REPLACES the whole
 *   configuration (a field the body leaves out takes its default, so callers
 *   always send every field) and answers the same document.
 *
 * The wire shape is snake_case, exactly as the server's
 * `TelemetryBadgeConfigResponse` (`crates/ah-rest-api-contract/src/telemetry_badge.rs`)
 * serializes it.
 *
 * Like `telemetry-health-client.ts` this is a thin `fetch` wrapper beside the
 * shared `@agent-harbor/rest-client`, and keeps that client's transport
 * contract: cookies are sent (`credentials: 'include'`), the `PUT` echoes the
 * CSRF cookie in the CSRF header, and a non-2xx answer rejects with the same
 * `ApiClientError` (RFC 7807 problem details parsed into `apiError`), so the
 * view can show the server's own explanation of a refused save.
 * https://www.rfc-editor.org/rfc/rfc7807
 */

import { ApiClientError, CSRF_COOKIE_NAME, CSRF_HEADER, readCookie } from '../api.js';

// =============================================================================
// Wire types (snake_case JSON, mirrors the server's badge settings DTOs)
// =============================================================================

/** A rolling window the badge can highlight. */
export type BadgeWindow = '7d' | '30d' | '90d';

/** A badge colour theme. */
export type BadgeTheme = 'dark' | 'light';

/** The per-category opt-ins; every flag defaults to `false` (hidden). */
export interface TelemetryBadgeVisibility {
  expose_project_and_repo_counts: boolean;
  expose_token_counts: boolean;
  expose_token_breakdown: boolean;
  expose_agent_families: boolean;
  expose_autonomous_sessions: boolean;
  expose_prevented_halts: boolean;
  expose_deep_research: boolean;
  expose_git_throughput: boolean;
  expose_codebase_totals: boolean;
}

/** A user's badge configuration: the `PUT` body. */
export interface TelemetryBadgeConfig {
  /** Whether the public badge is served at all. */
  enabled: boolean;
  /** The public handle the badge URL names; `null` until the user picks one. */
  handle: string | null;
  default_window: BadgeWindow;
  default_theme: BadgeTheme;
  /** Count only pull requests a forge webhook confirmed merged. */
  require_forge_verified_commits: boolean;
  visibility: TelemetryBadgeVisibility;
  /** Organizations the user hid from their badge (sorted, no duplicates). */
  hidden_org_ids: string[];
}

/** One row of the included-organizations list (owner-only, never public). */
export interface TelemetryBadgeOrganization {
  org_id: string;
  /** Its sessions feed the badge (neither hidden nor opted out). */
  included: boolean;
  /** The user hid it (`hidden_org_ids`). */
  hidden: boolean;
  /** The organization opted out of badges; the user cannot show it. */
  opted_out: boolean;
  /**
   * The user had sessions in it and is no longer a member of it; its sessions
   * still feed the badge unless hidden or opted out. Absent from an older
   * server's answer (read as `false`).
   */
  former_member?: boolean;
}

/** `GET` / `PUT /api/v1/user/telemetry-badge-config` response. */
export interface TelemetryBadgeConfigResponse extends TelemetryBadgeConfig {
  /** The save count: 0 for a user who never saved. */
  revision: number;
  /** The included-organizations list, sorted by id. */
  organizations: TelemetryBadgeOrganization[];
  /**
   * The server's public origin (scheme, no trailing `/`), or `null` when none
   * is configured. Absent from an older server's answer.
   */
  public_origin?: string | null;
}

// =============================================================================
// Client
// =============================================================================

export interface TelemetryBadgeClientOptions {
  /**
   * Base URL of the REST API including the version segment (e.g.
   * `/api/v1`). A trailing slash is stripped.
   */
  baseUrl: string;
  /** Optional fetch (defaults to `globalThis.fetch`), e.g. the auth-aware one. */
  fetch?: typeof fetch;
}

/** Path of the settings endpoint, relative to the versioned API base. */
const BADGE_CONFIG_PATH = '/user/telemetry-badge-config';

/** Thin client for the user's telemetry badge settings endpoints. */
export class TelemetryBadgeClient {
  private readonly baseUrl: string;
  private readonly fetchFn: typeof fetch;

  constructor(options: TelemetryBadgeClientOptions) {
    this.baseUrl = options.baseUrl.replace(/\/$/, '');
    const baseFetch = options.fetch ?? globalThis.fetch;
    if (!baseFetch) {
      throw new Error('TelemetryBadgeClient: no fetch implementation available');
    }
    // Preserve fetch's window context: wrap to avoid "Illegal invocation".
    this.fetchFn = (...args: Parameters<typeof fetch>) => baseFetch(...args);
  }

  /** Reads the signed-in user's badge settings. Rejects with `ApiClientError`. */
  getConfig(signal?: AbortSignal): Promise<TelemetryBadgeConfigResponse> {
    return this.requestJson<TelemetryBadgeConfigResponse>(BADGE_CONFIG_PATH, {
      method: 'GET',
      ...(signal ? { signal } : {}),
    });
  }

  /**
   * Replaces the signed-in user's badge settings with `config` and answers the
   * stored result. Rejects with `ApiClientError`: 400 for a malformed handle,
   * an enabled badge without a handle or too many hidden organizations; 409
   * when another user holds the handle.
   */
  putConfig(
    config: TelemetryBadgeConfig,
    signal?: AbortSignal,
  ): Promise<TelemetryBadgeConfigResponse> {
    const headers: Record<string, string> = { 'Content-Type': 'application/json' };
    // The server's cookie-session CSRF guard requires the double-submit token
    // on every mutating request, exactly as the shared REST client sends it.
    const csrf = readCookie(CSRF_COOKIE_NAME);
    if (csrf) headers[CSRF_HEADER] = csrf;
    return this.requestJson<TelemetryBadgeConfigResponse>(BADGE_CONFIG_PATH, {
      method: 'PUT',
      headers,
      body: JSON.stringify(config),
      ...(signal ? { signal } : {}),
    });
  }

  private async requestJson<T>(path: string, init: RequestInit): Promise<T> {
    const response = await this.fetchFn(`${this.baseUrl}${path}`, {
      ...init,
      credentials: 'include',
      headers: { Accept: 'application/json', ...(init.headers as Record<string, string>) },
    });
    if (!response.ok) {
      throw await ApiClientError.fromResponse(response);
    }
    const text = await response.text();
    try {
      return JSON.parse(text) as T;
    } catch {
      // A 2xx body that is not JSON means something other than the API
      // answered (an SPA fallback, a proxy page); say so instead of throwing a
      // bare SyntaxError.
      throw ApiClientError.fromNonJsonBody(response, text);
    }
  }
}
