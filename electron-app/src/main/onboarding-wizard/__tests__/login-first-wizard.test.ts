/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Login-First Onboarding M5: the GUI wizard's login-first plan and its
 * vault-aware decisions.
 *
 * These drive the functions `WizardStateManager` persists and navigates by
 * (`step-plan.ts`) and the ones the screens render from
 * (`vault-sync-steps.ts`), with REST bodies shaped exactly as
 * `crates/ah-rest-server/src/handlers/onboard.rs` serializes them. No stand-in
 * is used: the only injected pieces are `pollSignIn`'s status source, clock and
 * sleep, which replace the IPC call and real time so a poll that would take
 * seconds is asserted step by step. The real status source is exercised end to
 * end by `tests/e2e/onboarding-login-first.spec.ts`.
 */

import { expect, test } from '@playwright/test';

import {
  STEP_ORDER,
  asksConnect,
  mergeStepPlan,
  nextStepIn,
  planWizardSteps,
  previousStepIn,
  stepNumberIn,
} from '../step-plan';
import {
  agentRowView,
  browserProfilesToOffer,
  completionAccountLines,
  completionAgentSuffix,
  hasUnsyncedBrowserServices,
  initialAgentSelection,
  mergeAgentSelection,
  migrationRequestPaths,
  pollSignIn,
  syncedServicesNote,
  vaultSyncMessage,
  vaultSyncWarning,
  type SignInPhase,
} from '../vault-sync-steps';
import type {
  AgentStatusBody,
  BrowserProfileBody,
  OnboardingStatus,
  PlatformConnectionBody,
  ResidentModesBody,
  VaultSyncBody,
  WizardStep,
} from '../wizard-state';

// ---- Fixtures shaped like the REST bodies ----------------------------------

const ACCOUNT = 'alice@example.com';
const SERVER = 'https://agent-harbor.com';

function modes(remoteTasksAvailable: boolean): ResidentModesBody {
  return {
    autostart: { enabled: false, available: true },
    acceptRemoteTasks: remoteTasksAvailable
      ? { enabled: false, available: true }
      : { enabled: false, available: false, reason: 'Sign in to enable' },
    quickLaunchShortcuts: { enabled: false, available: false, reason: 'Not available' },
    alwaysOnVoice: { enabled: false, available: false, reason: 'Not available' },
  };
}

function connection(signedIn: boolean, vaultSync?: VaultSyncBody): PlatformConnectionBody {
  return {
    signedIn,
    server: SERVER,
    account: signedIn ? ACCOUNT : undefined,
    deviceName: 'test-machine',
    enrollmentState: signedIn ? 'connecting' : 'none',
    vaultSync,
  };
}

const VAULT_SYNC: VaultSyncBody = {
  synced: true,
  syncedAgents: ['claude-code'],
  syncedBrowserProfiles: ['default'],
  syncedServices: ['Claude'],
};

/** Before sign-in: Claude Code installed with nothing; Codex with a local login. */
const AGENTS_BEFORE: AgentStatusBody[] = [
  {
    name: 'claude-code',
    installed: true,
    authenticated: false,
    already_synced: false,
    credential_source: 'none',
  },
  {
    name: 'codex',
    installed: true,
    authenticated: true,
    already_synced: false,
    credential_source: 'system-importable',
  },
  {
    name: 'gemini',
    installed: true,
    authenticated: false,
    already_synced: false,
    credential_source: 'none',
  },
  {
    name: 'copilot',
    installed: false,
    authenticated: false,
    already_synced: false,
    credential_source: 'none',
  },
];

/** After the pull: Claude Code's login came from the vault. */
const AGENTS_AFTER: AgentStatusBody[] = AGENTS_BEFORE.map(agent =>
  agent.name === 'claude-code'
    ? { ...agent, authenticated: true, already_synced: true, credential_source: 'vault-synced' }
    : agent,
);

function chrome(claudeSynced: boolean, chatgptSynced: boolean): BrowserProfileBody {
  return {
    browser_name: 'Google Chrome',
    profile_name: 'Default',
    profile_path: '/home/alice/.config/google-chrome/Default',
    services: [
      { service: 'Claude', has_cookies: true, already_synced: claudeSynced },
      { service: 'ChatGPT', has_cookies: true, already_synced: chatgptSynced },
      { service: 'Gemini', has_cookies: false, already_synced: false },
    ],
  };
}

function status(
  platform: string,
  platformConnection: PlatformConnectionBody | undefined,
  agents: AgentStatusBody[],
): OnboardingStatus {
  return {
    onboarding_completed: false,
    platform,
    platformConnection,
    modes: modes(platformConnection?.signedIn ?? false),
    daemon: { installed: false, running: false, plist_path: '', socket_path: '' },
    cli_symlink: { exists: false, path: '/usr/local/bin/ah' },
    fskit_extension: { activated: false, bundle_id: 'x' },
    multiplexers: [],
    agents,
  };
}

/** A `pollSignIn` driver: each call answers the next body, time advances per sleep. */
function scriptedStatus(bodies: Array<PlatformConnectionBody | Error>) {
  let clock = 0;
  let calls = 0;
  return {
    fetch: async () => {
      const body = bodies[Math.min(calls, bodies.length - 1)];
      calls += 1;
      if (body instanceof Error) throw body;
      return body;
    },
    sleep: async (ms: number) => {
      clock += ms;
    },
    now: () => clock,
    calls: () => calls,
  };
}

/** "Step X of Y" for every step of `plan`, as the header renders it. */
function headers(plan: WizardStep[]): string[] {
  return plan.map(step => `${step}: Step ${stepNumberIn(plan, step)} of ${plan.length}`);
}

/** An account that already has a theme: the Theme step is not asked. */
const ACCOUNT_THEME = 'fjord';

// ---- The milestone's named test ---------------------------------------------

test.describe('Login-First Onboarding M5 — GUI wizard', () => {
  test('onboarding wizard runs connect and vault sync before agent and browser setup', async () => {
    // A signed-out Linux machine with a local Chrome profile holding Claude
    // and ChatGPT sessions the vault does not hold yet.
    const before = status('linux', connection(false), AGENTS_BEFORE);
    // The account already has a theme, so the Theme step is not asked
    // (theme-step.test.ts covers it).
    const fresh = planWizardSteps(before, [chrome(false, false)], null, ACCOUNT_THEME);
    expect(fresh.askConnect).toBe(true);
    expect(fresh.steps).toEqual([
      'welcome',
      'connect-account',
      'run-modes',
      'agent-setup',
      'browser-migration',
      'completion',
    ]);
    // Connect is Step 2 and Run Modes Step 3, ahead of agent and browser
    // setup, and the header agrees with the step count for every step.
    expect(headers(fresh.steps)).toEqual([
      'welcome: Step 1 of 6',
      'connect-account: Step 2 of 6',
      'run-modes: Step 3 of 6',
      'agent-setup: Step 4 of 6',
      'browser-migration: Step 5 of 6',
      'completion: Step 6 of 6',
    ]);
    expect(nextStepIn(fresh.steps, 'welcome')).toBe('connect-account');

    // On macOS the platform steps follow the two decisions.
    const mac = planWizardSteps(
      status('darwin', connection(false), AGENTS_BEFORE),
      [chrome(false, false)],
      null,
      ACCOUNT_THEME,
    );
    expect(headers(mac.steps)).toEqual([
      'welcome: Step 1 of 8',
      'connect-account: Step 2 of 8',
      'run-modes: Step 3 of 8',
      'system-setup: Step 4 of 8',
      'fskit-activation: Step 5 of 8',
      'agent-setup: Step 6 of 8',
      'browser-migration: Step 7 of 8',
      'completion: Step 8 of 8',
    ]);

    // Sign in on Step 2. The status reports signed in before the vault pull
    // finishes; the step says it is syncing until `vaultSync` arrives.
    const script = scriptedStatus([
      connection(false),
      connection(true),
      connection(true),
      connection(true, VAULT_SYNC),
    ]);
    const phases: SignInPhase[] = [];
    const outcome = await pollSignIn(script.fetch, {
      intervalMs: 1000,
      approvalTimeoutMs: 600_000,
      syncTimeoutMs: 30_000,
      onPhase: phase => phases.push(phase),
      sleep: script.sleep,
      now: script.now,
    });
    expect(phases).toEqual(['waiting-for-approval', 'syncing']);
    expect(outcome.kind).toBe('synced');
    expect(script.calls()).toBe(4);

    // The confirmation panel shows the synced vault counts.
    expect(vaultSyncMessage(outcome.status?.vaultSync)).toBe(
      'Synced 1 agent credential (Claude Code) and 1 browser profile from your vault.',
    );
    expect(vaultSyncWarning(outcome.status?.vaultSync)).toBeNull();

    // The wizard re-reads the status while still on Step 2. The vault now
    // covers every local browser session, so the browser step drops out;
    // signing in made the remote-tasks toggle usable. Connect keeps Step 2.
    const after = status('linux', connection(true, VAULT_SYNC), AGENTS_AFTER);
    const refreshed = planWizardSteps(
      after,
      [chrome(true, true)],
      {
        steps: fresh.steps,
        askConnect: fresh.askConnect,
        currentStep: 'connect-account',
        signInSkipped: false,
      },
      ACCOUNT_THEME,
    );
    expect(refreshed.askConnect).toBe(true);
    expect(refreshed.steps).not.toContain('browser-migration');
    expect(headers(refreshed.steps)).toEqual([
      'welcome: Step 1 of 5',
      'connect-account: Step 2 of 5',
      'run-modes: Step 3 of 5',
      'agent-setup: Step 4 of 5',
      'completion: Step 5 of 5',
    ]);
    expect(nextStepIn(refreshed.steps, 'connect-account')).toBe('run-modes');
    expect(nextStepIn(refreshed.steps, 'agent-setup')).toBe('completion');
    // Back from Run Modes does not offer the sign-in that already happened.
    expect(previousStepIn(refreshed.steps, 'run-modes', true)).toBe('welcome');

    // Agent setup: the synced agent is badged and pre-selected with no
    // import; the local Codex login is offered its import and not
    // pre-selected; an agent with nothing to import is offered only
    // Authenticate; an agent that is not installed is offered nothing.
    const rows = Object.fromEntries(AGENTS_AFTER.map(a => [a.name, agentRowView(a)]));
    expect(rows['claude-code']).toEqual({
      badge: 'Synced from Vault ✓',
      badgeClass: 'status-synced',
      selectable: true,
      canImport: false,
      canAuthenticate: false,
    });
    expect(rows.codex).toEqual({
      badge: 'Not authenticated',
      badgeClass: 'status-not-authenticated',
      selectable: true,
      canImport: true,
      canAuthenticate: true,
    });
    expect(rows.gemini.canImport).toBe(false);
    expect(rows.gemini.canAuthenticate).toBe(true);
    expect(rows.copilot).toMatchObject({ canImport: false, canAuthenticate: false });
    expect([...initialAgentSelection(AGENTS_AFTER, [])]).toEqual(['claude-code']);

    // Browser cookies the vault already holds are not offered, and only the
    // unsynced service of a partly synced profile would migrate.
    const partly = browserProfilesToOffer([chrome(true, false)]);
    expect(partly.map(o => [o.label, o.unsynced])).toEqual([
      ['Google Chrome / Default', ['ChatGPT']],
    ]);
    expect(syncedServicesNote(partly[0])).toBe('(Claude already synced from vault ✓)');
    expect(browserProfilesToOffer([chrome(true, true)])).toEqual([]);
    expect(hasUnsyncedBrowserServices([chrome(true, true)])).toBe(false);
    expect(
      migrationRequestPaths(
        browserProfilesToOffer([chrome(true, true)]),
        new Set([chrome(true, true).profile_path]),
      ),
    ).toEqual([]);

    // The completion screen reports the account and what the vault provided.
    expect(completionAccountLines(after.platformConnection)).toEqual([
      `${ACCOUNT} (1 agent credential & 1 browser profile synced)`,
    ]);
    expect(completionAgentSuffix(AGENTS_AFTER[0])).toBe('(synced from vault)');
    expect(completionAgentSuffix(AGENTS_AFTER[1])).toBe('(authenticated)');
  });

  // ---- The rules the named test relies on, each pinned on its own ----------

  test('the step plan runs in login-first order and never numbers past its count', () => {
    expect(STEP_ORDER.indexOf('connect-account')).toBeLessThan(STEP_ORDER.indexOf('agent-setup'));
    expect(STEP_ORDER.indexOf('run-modes')).toBeLessThan(STEP_ORDER.indexOf('system-setup'));
    expect(STEP_ORDER.indexOf('agent-setup')).toBeLessThan(STEP_ORDER.indexOf('browser-migration'));
    // A step absent from the plan (a state resumed from an older build) is
    // numbered where it would sit.
    const plan: WizardStep[] = ['welcome', 'agent-setup', 'completion'];
    expect(stepNumberIn(plan, 'run-modes')).toBe(2);
    expect(stepNumberIn(plan, 'browser-migration')).toBe(3);
    expect(stepNumberIn([], 'welcome')).toBe(1);
    expect(nextStepIn(plan, 'completion')).toBeNull();
    expect(previousStepIn(plan, 'welcome', false)).toBeNull();
  });

  test('a step the user is on or has passed keeps its place when the plan is recomputed', () => {
    const previous: WizardStep[] = [
      'welcome',
      'connect-account',
      'run-modes',
      'agent-setup',
      'browser-migration',
      'completion',
    ];
    // On the browser step, after its own migration synced what it offered.
    const recomputed: WizardStep[] = ['welcome', 'run-modes', 'agent-setup', 'completion'];
    expect(mergeStepPlan(previous, recomputed, 'browser-migration')).toEqual(previous);
    // On welcome, everything ahead is re-decided.
    expect(mergeStepPlan(previous, recomputed, 'welcome')).toEqual(recomputed);
    // On run-modes, the passed connect step stays and the browser step drops.
    expect(mergeStepPlan(previous, recomputed, 'run-modes')).toEqual([
      'welcome',
      'connect-account',
      'run-modes',
      'agent-setup',
      'completion',
    ]);
  });

  test('the connect step is asked only of a signed-out machine that has not declined', () => {
    expect(asksConnect(status('linux', connection(false), []), false)).toBe(true);
    expect(asksConnect(status('linux', connection(true), []), false)).toBe(false);
    expect(asksConnect(status('linux', connection(false), []), true)).toBe(false);
    // A server without an onboarding backend cannot tell, and refuses sign-in.
    expect(asksConnect(status('linux', undefined, []), false)).toBe(false);
    // A run that skipped the sign-in does not count the step again.
    const skipped = planWizardSteps(status('linux', connection(false), []), [], {
      signInSkipped: true,
    });
    expect(skipped.steps).not.toContain('connect-account');
  });

  test('a re-read agent list keeps deselections and ticks only newly synced agents', () => {
    // The user unticked Codex (authenticated, not synced) and kept nothing else.
    const authenticatedCodex = AGENTS_BEFORE.map(a =>
      a.name === 'codex' ? { ...a, credential_source: 'local-registry' as const } : a,
    );
    const start = initialAgentSelection(authenticatedCodex, []);
    expect([...start]).toEqual(['codex']);
    start.delete('codex');
    // Claude Code becomes synced; Codex stays unticked.
    const next = authenticatedCodex.map(a =>
      a.name === 'claude-code'
        ? {
            ...a,
            authenticated: true,
            already_synced: true,
            credential_source: 'vault-synced' as const,
          }
        : a,
    );
    expect([...mergeAgentSelection(authenticatedCodex, next, start)]).toEqual(['claude-code']);
    // A synced agent the user then unticks stays unticked on the next re-read.
    expect([...mergeAgentSelection(next, next, new Set())]).toEqual([]);
    // Back to the agent step after confirming it: the confirmed selection
    // stands, so a synced agent the user unticked is not ticked again.
    expect([...initialAgentSelection(next, ['codex'], true)]).toEqual(['codex']);
    expect([...initialAgentSelection(next, ['codex'], false)].sort()).toEqual([
      'claude-code',
      'codex',
    ]);
    // An agent that can no longer be selected is dropped from the selection.
    const gone = next.map(a => (a.name === 'claude-code' ? { ...a, installed: false } : a));
    expect([...mergeAgentSelection(next, gone, new Set(['claude-code']))]).toEqual([]);
  });

  test('import is offered only for credentials found in a local system location', () => {
    for (const source of ['vault-synced', 'local-registry', 'none'] as const) {
      expect(
        agentRowView({
          name: 'codex',
          installed: true,
          authenticated: false,
          credential_source: source,
        }).canImport,
        source,
      ).toBe(false);
    }
    // An older server that reports no credential source offers no import.
    expect(agentRowView({ name: 'codex', installed: true, authenticated: false }).canImport).toBe(
      false,
    );
  });

  test('the sign-in poll ends on expiry, cancel, or a pull that never reports', async () => {
    const expired = scriptedStatus([connection(false)]);
    const outcome = await pollSignIn(expired.fetch, {
      intervalMs: 1000,
      approvalTimeoutMs: 5000,
      syncTimeoutMs: 30_000,
      sleep: expired.sleep,
      now: expired.now,
    });
    expect(outcome.kind).toBe('expired');

    // A failing poll is retried, not fatal; a pull that never reports ends
    // signed in after the sync bound, so the wizard can move on.
    const unsynced = scriptedStatus([new Error('busy'), connection(true)]);
    const signedIn = await pollSignIn(unsynced.fetch, {
      intervalMs: 1000,
      approvalTimeoutMs: 600_000,
      syncTimeoutMs: 3000,
      sleep: unsynced.sleep,
      now: unsynced.now,
    });
    expect(signedIn.kind).toBe('signed-in');
    expect(unsynced.now()).toBeLessThan(10_000);

    let polls = 0;
    const cancelled = await pollSignIn(
      async () => {
        polls += 1;
        return connection(false);
      },
      {
        intervalMs: 1000,
        approvalTimeoutMs: 600_000,
        syncTimeoutMs: 30_000,
        isCancelled: () => polls >= 2,
        sleep: async () => {},
      },
    );
    expect(cancelled.kind).toBe('cancelled');
    expect(polls).toBe(2);
  });

  test('a pull that failed is reported as a warning, never as a failed sign-in', () => {
    const failed: VaultSyncBody = {
      synced: false,
      syncedAgents: [],
      syncedBrowserProfiles: [],
      syncedServices: [],
      error: 'the vault is locked',
    };
    expect(vaultSyncMessage(failed)).toBeNull();
    expect(vaultSyncWarning(failed)).toContain('the vault is locked');
    expect(completionAccountLines(connection(true, failed))).toEqual([
      ACCOUNT,
      'Vault not fully synced: the vault is locked',
    ]);
    // A clean pull that brought nothing still says so.
    expect(vaultSyncMessage({ ...failed, synced: true, error: undefined })).toBe(
      'Synced 0 agent credentials and 0 browser profiles from your vault.',
    );
    expect(completionAccountLines(connection(false))).toEqual([]);
  });
});
