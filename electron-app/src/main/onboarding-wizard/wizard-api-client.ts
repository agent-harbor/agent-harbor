/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * REST API client for onboarding wizard
 *
 * Calls the onboarding endpoints from M29 to perform system setup,
 * agent configuration, and status checks.
 */

import type {
  BrowserProfileBody,
  OnboardingStatus,
  PlatformConnectionBody,
  ResidentModesBody,
  SignInPromptBody,
} from './wizard-state';

export interface SystemSetupRequest {
  install_daemon: boolean;
  create_cli_symlink: boolean;
}

export interface SystemSetupResponse {
  daemon_installed: boolean;
  cli_symlink_created: boolean;
  errors: string[];
}

export interface SelectToolsRequest {
  multiplexer?: string;
  agents: string[];
}

export interface SelectToolsResponse {
  success: boolean;
  config_path: string;
}

export interface ImportCredentialsRequest {
  agent: string;
  account_name: string;
}

export interface ImportCredentialsResponse {
  success: boolean;
  imported_from?: string;
  /** Why the import did not happen, in the user's terms. */
  error?: string;
}

export interface ReauthProviderRequest {
  agent: string;
  account_name: string;
  browser_profile?: string;
  timeout_seconds?: number;
}

export interface ReauthProviderResponse {
  success: boolean;
  method: string;
  browser_profile: string;
  error?: string;
}

export interface BrowserProfilesResponse {
  profiles: BrowserProfileBody[];
}

export interface MigrationResult {
  source: string;
  cookies_written: number;
  cookies_skipped: number;
  warnings: string[];
}

export interface MigrateCookiesResponse {
  results: MigrationResult[];
}

export interface CompleteSessionImportSummary {
  enabled: boolean;
  triggered: boolean;
  in_progress: boolean;
  imported: number;
  skipped: number;
  failed: number;
  agents: string[];
  error?: string;
}

export interface CompleteResponse {
  success: boolean;
  onboarding_completed_at: string;
  session_import?: CompleteSessionImportSummary;
}

export interface EnableFskitResponse {
  success: boolean;
  newly_enabled: boolean;
  activated: boolean;
  error?: string;
}

export class WizardApiClient {
  private baseUrl: string;

  constructor(baseUrl?: string) {
    // Use provided baseUrl, or WEBUI_URL env var (for tests), or default
    this.baseUrl = baseUrl || process.env.WEBUI_URL || 'http://localhost:3721';
  }

  /**
   * Get comprehensive onboarding status
   */
  async getStatus(): Promise<OnboardingStatus> {
    const response = await fetch(`${this.baseUrl}/api/onboard/status`);
    if (!response.ok) {
      throw new Error(`Failed to get onboarding status: ${response.statusText}`);
    }
    return response.json();
  }

  /**
   * Install daemon and/or create CLI symlink (macOS only)
   */
  async systemSetup(request: SystemSetupRequest): Promise<SystemSetupResponse> {
    const response = await fetch(`${this.baseUrl}/api/onboard/system-setup`, {
      method: 'POST',
      headers: {
        'Content-Type': 'application/json',
      },
      body: JSON.stringify(request),
    });

    if (!response.ok) {
      throw new Error(`Failed to perform system setup: ${response.statusText}`);
    }

    return response.json();
  }

  /**
   * Persist multiplexer and agent selections
   */
  async selectTools(request: SelectToolsRequest): Promise<SelectToolsResponse> {
    const response = await fetch(`${this.baseUrl}/api/onboard/select-tools`, {
      method: 'POST',
      headers: {
        'Content-Type': 'application/json',
      },
      body: JSON.stringify(request),
    });

    if (!response.ok) {
      const errorText = await response.text();
      throw new Error(`Failed to save selections: ${errorText}`);
    }

    return response.json();
  }

  /**
   * Import credentials from system locations
   */
  async importCredentials(request: ImportCredentialsRequest): Promise<ImportCredentialsResponse> {
    const response = await fetch(`${this.baseUrl}/api/onboard/import-credentials`, {
      method: 'POST',
      headers: {
        'Content-Type': 'application/json',
      },
      body: JSON.stringify(request),
    });

    if (!response.ok) {
      throw new Error(`Failed to import credentials: ${response.statusText}`);
    }

    return response.json();
  }

  /**
   * Re-authenticate an agent through its provider's web login
   * (`POST /api/onboard/reauth-provider`). Blocks until the login finishes or
   * the server's timeout runs out, because a human completes it in a browser.
   */
  async reauthProvider(request: ReauthProviderRequest): Promise<ReauthProviderResponse> {
    const response = await fetch(`${this.baseUrl}/api/onboard/reauth-provider`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(request),
    });
    if (!response.ok) {
      throw new Error(`Failed to authenticate: ${response.statusText}`);
    }
    return response.json();
  }

  /**
   * Local browser profiles holding AI service sessions, each service marked
   * `already_synced` when the vault already provided it.
   *
   * A server that does not serve the endpoint (or answers something that is
   * not a profile list) yields no profiles: the browser step then has nothing
   * to offer and is skipped, which is the safe reading — it never migrates on
   * a guess.
   */
  async browserProfiles(): Promise<BrowserProfileBody[]> {
    const response = await fetch(`${this.baseUrl}/api/onboard/browser-profiles`);
    if (!response.ok) {
      throw new Error(`Failed to list browser profiles: ${response.statusText}`);
    }
    const body = (await response.json()) as Partial<BrowserProfilesResponse> | null;
    return Array.isArray(body?.profiles) ? body.profiles : [];
  }

  /** Migrate the unsynced AI sessions of `profilePaths` into the managed profile. */
  async migrateCookies(profilePaths: string[]): Promise<MigrateCookiesResponse> {
    const response = await fetch(`${this.baseUrl}/api/onboard/migrate-cookies`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ profile_paths: profilePaths }),
    });
    if (!response.ok) {
      throw new Error(`Failed to migrate browser sessions: ${response.statusText}`);
    }
    return response.json();
  }

  /**
   * Enable the FSKit extension (macOS only)
   */
  async enableFskit(): Promise<EnableFskitResponse> {
    const response = await fetch(`${this.baseUrl}/api/onboard/enable-fskit`, {
      method: 'POST',
      headers: {
        'Content-Type': 'application/json',
      },
    });

    if (!response.ok) {
      throw new Error(`Failed to enable FSKit extension: ${response.statusText}`);
    }

    return response.json();
  }

  /**
   * Start the device grant for this machine (Fleet-Connect M6).
   *
   * Returns as soon as the grant is issued, carrying the code the wizard shows.
   * It deliberately does NOT wait for the human to finish: the step polls
   * {@link signInStatus} and is free to move on while enrollment is still
   * `connecting`. The answer is what to show meanwhile (a device code), never
   * whether the machine is signed in.
   */
  async signIn(server?: string): Promise<SignInPromptBody> {
    const response = await fetch(`${this.baseUrl}/api/onboard/sign-in`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(server ? { server } : {}),
    });
    if (!response.ok) {
      throw new Error(`Failed to start sign-in: ${response.statusText}`);
    }
    return response.json();
  }

  /** What the daemon's reconciliation actually produced. */
  async signInStatus(): Promise<PlatformConnectionBody> {
    const response = await fetch(`${this.baseUrl}/api/onboard/sign-in/status`);
    if (!response.ok) {
      throw new Error(`Failed to get sign-in status: ${response.statusText}`);
    }
    return response.json();
  }

  /**
   * Switch one resident mode, and read back the resolved state of EVERY mode.
   *
   * A mode the machine refused comes back disabled with its reason rather than
   * as the value that was asked for, so the caller must render what it is
   * given instead of assuming the request took effect.
   */
  async setMode(mode: string, enabled: boolean): Promise<ResidentModesBody> {
    const response = await fetch(`${this.baseUrl}/api/onboard/modes`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ mode, enabled }),
    });
    if (!response.ok) {
      throw new Error(`Failed to set mode ${mode}: ${response.statusText}`);
    }
    return response.json();
  }

  /**
   * Mark onboarding as completed, passing the user's third-party session import
   * preference (omitting it defaults to `"Import all"` on the server).
   */
  async complete(sessionImport?: {
    enabled: boolean;
    agents: string[];
  }): Promise<CompleteResponse> {
    const response = await fetch(`${this.baseUrl}/api/onboard/complete`, {
      method: 'POST',
      headers: {
        'Content-Type': 'application/json',
      },
      body: JSON.stringify(sessionImport ? { session_import: sessionImport } : {}),
    });

    if (!response.ok) {
      throw new Error(`Failed to mark onboarding complete: ${response.statusText}`);
    }

    return response.json();
  }
  /**
   * The account's `theme` (`GET /api/v1/user/preferences`; Themes.md THM-8a),
   * or `undefined` when it is unset or the hub cannot say (no endpoint, not
   * signed in, no answer): the Theme step is then asked. Never throws.
   */
  async getAccountTheme(): Promise<string | undefined> {
    try {
      const response = await fetch(`${this.baseUrl}/api/v1/user/preferences`, {
        signal: AbortSignal.timeout(5000),
      });
      if (!response.ok) return undefined;
      const body = (await response.json()) as { theme?: unknown };
      return typeof body?.theme === 'string' ? body.theme : undefined;
    } catch {
      return undefined;
    }
  }

  /**
   * Writes the Theme step's choice as the account's `theme` (merge: only that
   * field). Best-effort (THM-8f): resolves `false` instead of throwing when the
   * hub keeps no preferences or does not answer.
   */
  async setAccountTheme(theme: string): Promise<boolean> {
    try {
      const response = await fetch(`${this.baseUrl}/api/v1/user/preferences`, {
        method: 'PUT',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ theme }),
        signal: AbortSignal.timeout(5000),
      });
      return response.ok;
    } catch {
      return false;
    }
  }
}
