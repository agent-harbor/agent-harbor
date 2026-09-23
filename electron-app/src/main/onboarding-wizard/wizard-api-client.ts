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

import type { PlatformConnectionBody, ResidentModesBody, OnboardingStatus } from './wizard-state';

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
}

export interface CompleteResponse {
  success: boolean;
  onboarding_completed_at: string;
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
   * `connecting`.
   */
  async signIn(server?: string): Promise<PlatformConnectionBody> {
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
   * Mark onboarding as completed
   */
  async complete(): Promise<CompleteResponse> {
    const response = await fetch(`${this.baseUrl}/api/onboard/complete`, {
      method: 'POST',
      headers: {
        'Content-Type': 'application/json',
      },
    });

    if (!response.ok) {
      throw new Error(`Failed to mark onboarding complete: ${response.statusText}`);
    }

    return response.json();
  }
}
