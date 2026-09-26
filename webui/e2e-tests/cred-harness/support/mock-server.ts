/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Reusable harness for driving the hermetic `ah-cred-test-server` from
 * Playwright. Later Credential-Automation milestones (M2 browser login
 * automation, M5 refresh orchestration, ...) consume this helper to script the
 * mock and drive real Chromium through navigate → submit → token.
 *
 * The binary is located via `AH_CRED_TEST_SERVER_BIN` (set by the
 * `just test-cred-mock-e2e` target after building it); a workspace-relative
 * fallback keeps ad-hoc `npx playwright test` runs working.
 */

import { spawn, type ChildProcessWithoutNullStreams } from 'node:child_process';
import { existsSync } from 'node:fs';
import path from 'node:path';

/** The runtime toggles exposed by the mock's `POST /api/config`. */
export interface MockConfig {
  expired?: boolean;
  require_2fa?: boolean;
  drift?: boolean;
  failure?: boolean;
  usage_exhausted?: boolean;
  /** Attestation-enforcing relying party: rejects non-attested soft passkeys. */
  attestation_required?: boolean;
}

/** The provider-class login shapes the mock serves. */
export type ProviderClass = 'password' | 'totp' | 'webauthn' | 'oauth' | 'email';

const WORKSPACE_ROOT = path.resolve(__dirname, '../../../..');

function resolveBinary(): string {
  const fromEnv = process.env.AH_CRED_TEST_SERVER_BIN;
  if (fromEnv && existsSync(fromEnv)) return fromEnv;
  // Honor a redirected cargo target dir (this repo sets CARGO_TARGET_DIR to a
  // shared cache) before falling back to the workspace-local ./target.
  const targetRoots = [
    process.env.CARGO_TARGET_DIR,
    path.join(WORKSPACE_ROOT, 'target'),
  ].filter((p): p is string => !!p);
  for (const root of targetRoots) {
    for (const profile of ['debug', 'release']) {
      const candidate = path.join(root, profile, 'ah-cred-test-server');
      if (existsSync(candidate)) return candidate;
    }
  }
  throw new Error(
    'ah-cred-test-server binary not found. Build it first: ' +
      '`cargo build -p ah-cred-test-server` (the `just test-cred-mock-e2e` target does this).',
  );
}

/** A running mock provider instance. */
export class CredMockServer {
  private constructor(
    public readonly baseUrl: string,
    private readonly child: ChildProcessWithoutNullStreams,
  ) {}

  /** Spawn the mock on an ephemeral loopback port and wait until it listens. */
  static async start(initial: MockConfig = {}): Promise<CredMockServer> {
    const bin = resolveBinary();
    const args: string[] = ['--port', '0'];
    if (initial.expired) args.push('--expired');
    if (initial.require_2fa) args.push('--require-2fa');
    if (initial.drift) args.push('--drift');
    if (initial.failure) args.push('--failure');
    if (initial.usage_exhausted) args.push('--usage-exhausted');
    if (initial.attestation_required) args.push('--attestation-required');

    const child = spawn(bin, args, { stdio: ['ignore', 'pipe', 'pipe'] });

    const baseUrl = await new Promise<string>((resolve, reject) => {
      const timer = setTimeout(
        () => reject(new Error('timed out waiting for ah-cred-test-server to listen')),
        15_000,
      );
      let buf = '';
      child.stdout.on('data', (chunk: Buffer) => {
        buf += chunk.toString('utf8');
        const match = buf.match(/AH_CRED_TEST_SERVER_LISTENING\s+(\S+)/);
        if (match) {
          clearTimeout(timer);
          resolve(`http://${match[1]}`);
        }
      });
      child.on('error', (err) => {
        clearTimeout(timer);
        reject(err);
      });
      child.on('exit', (code) => {
        clearTimeout(timer);
        reject(new Error(`ah-cred-test-server exited early with code ${code}`));
      });
    });

    return new CredMockServer(baseUrl, child);
  }

  /** URL of a provider-class login page. */
  loginUrl(providerClass: ProviderClass): string {
    return `${this.baseUrl}/${providerClass}/login`;
  }

  /** Overwrite the mock's runtime toggles. */
  async setConfig(config: MockConfig): Promise<void> {
    const body: Required<MockConfig> = {
      expired: false,
      require_2fa: false,
      drift: false,
      failure: false,
      usage_exhausted: false,
      attestation_required: false,
      ...config,
    };
    const resp = await fetch(`${this.baseUrl}/api/config`, {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify(body),
    });
    if (!resp.ok) throw new Error(`setConfig failed: ${resp.status}`);
  }

  /** Reset the simulated usage/limit state. */
  async reset(): Promise<void> {
    const resp = await fetch(`${this.baseUrl}/api/reset`, { method: 'POST' });
    if (!resp.ok) throw new Error(`reset failed: ${resp.status}`);
  }

  /** Terminate the mock process. */
  async stop(): Promise<void> {
    if (this.child.exitCode !== null) return;
    await new Promise<void>((resolve) => {
      this.child.on('exit', () => resolve());
      this.child.kill('SIGTERM');
      setTimeout(() => {
        if (this.child.exitCode === null) this.child.kill('SIGKILL');
        resolve();
      }, 2_000);
    });
  }
}
