/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The decisions behind the login-first wizard's vault-aware screens: what the
 * connect step says once the post-sign-in pull has run, how it waits for that
 * pull, which agents the agent step pre-selects and offers to import, and which
 * browser sessions the browser step offers to migrate
 * (User-Onboarding.md § GUI Step 2, § GUI Step 6, § GUI Step 7, § Completion).
 *
 * Plain functions, kept out of the `.tsx` screens for the reason
 * `fleet-steps.ts` gives: they are the part that can be wrong, and the `unit`
 * Playwright project runs them under Node with no DOM. The TUI wizard
 * (`crates/ah-cli/src/onboard/wizard.rs`) is the reference behaviour and the
 * wording follows it where the GUI spec does not set its own.
 */

import type {
  AgentStatusBody,
  BrowserProfileBody,
  PlatformConnectionBody,
  VaultSyncBody,
} from './wizard-state';

/**
 * Display names for the onboarding agent ids the REST surface reports.
 *
 * The REST status carries only the id, so the GUI names them as `ah-core`'s
 * agent detection does (`detect_agents_in`, `crates/ah-core/src/onboard/
 * detection.rs`) and shows any other id as it is.
 */
const AGENT_DISPLAY_NAMES: Record<string, string> = {
  'claude-code': 'Claude Code',
  codex: 'Codex',
  copilot: 'Copilot',
  gemini: 'Gemini',
  amp: 'Amp Code',
  opencode: 'OpenCode',
};

/** The name the wizard shows for the agent `id`. */
export function agentDisplayName(id: string): string {
  return AGENT_DISPLAY_NAMES[id] ?? id;
}

/** `"1 agent credential"`, `"2 agent credentials"` — the TUI's `count_of`. */
export function countOf(count: number, noun: string): string {
  return `${count} ${noun}${count === 1 ? '' : 's'}`;
}

// ---- Connect step: the post-sign-in vault pull -----------------------------

/**
 * The line the connect step's confirmation panel shows about the vault pull,
 * or `null` while no pull has been reported.
 *
 * `Synced 1 agent credential (Claude Code) and 1 browser profile from your
 * vault.` A pull that brought nothing but ran cleanly says so too, so the user
 * is not left wondering whether it ran.
 */
export function vaultSyncMessage(vaultSync: VaultSyncBody | undefined): string | null {
  if (!vaultSync) return null;
  const agents = vaultSync.syncedAgents ?? [];
  const profiles = vaultSync.syncedBrowserProfiles ?? [];
  if (agents.length === 0 && profiles.length === 0 && !(vaultSync.synced && !vaultSync.error)) {
    return null;
  }
  const named = agents.length > 0 ? ` (${agents.map(agentDisplayName).join(', ')})` : '';
  return (
    `Synced ${countOf(agents.length, 'agent credential')}${named} and ` +
    `${countOf(profiles.length, 'browser profile')} from your vault.`
  );
}

/**
 * Why the pull did not bring everything, or `null` when it did.
 *
 * Never presented as a failure of the sign-in: the next steps still offer the
 * local imports the vault could not replace.
 */
export function vaultSyncWarning(vaultSync: VaultSyncBody | undefined): string | null {
  if (!vaultSync?.error) return null;
  return (
    `Your vault was not fully synced: ${vaultSync.error}. ` +
    'You can still import credentials in the next steps.'
  );
}

/** `Signed in as alice@example.com`, or the server when no account is known. */
export function signedInMessage(connection: PlatformConnectionBody | undefined): string | null {
  if (!connection?.signedIn) return null;
  return `Signed in as ${connection.account ?? connection.server}`;
}

/** What the connect step is waiting for while it polls. */
export type SignInPhase = 'waiting-for-approval' | 'syncing';

export type SignInOutcome =
  /** Signed in, and the pull reported (`vaultSync` is set). */
  | { kind: 'synced'; status: PlatformConnectionBody }
  /** Signed in, but the pull did not report within the sync bound. */
  | { kind: 'signed-in'; status: PlatformConnectionBody }
  /** The sign-in was not approved within the approval bound. */
  | { kind: 'expired'; status: PlatformConnectionBody | null }
  | { kind: 'cancelled'; status: PlatformConnectionBody | null };

export interface SignInPollOptions {
  /** Between polls. */
  intervalMs: number;
  /** The longest wait for the human to approve the sign-in. */
  approvalTimeoutMs: number;
  /** The longest wait for the post-sign-in pull once signed in. */
  syncTimeoutMs: number;
  /** Told each time the phase changes, so the screen can say what it waits for. */
  onPhase?: (phase: SignInPhase) => void;
  /** Checked before every poll; `true` ends the wait as `cancelled`. */
  isCancelled?: () => boolean;
  /** Injected so a test can run the loop without real time passing. */
  sleep?: (ms: number) => Promise<void>;
  now?: () => number;
}

/** The approval bound: the device grants Agent Harbor issues last 10 minutes. */
export const SIGN_IN_APPROVAL_TIMEOUT_MS = 10 * 60_000;
/** The pull bound, matching the TUI's pre-wizard pull bound. */
export const VAULT_SYNC_TIMEOUT_MS = 30_000;
export const SIGN_IN_POLL_INTERVAL_MS = 1_000;

/**
 * Poll `GET /api/onboard/sign-in/status` (through `fetchStatus`) until the
 * sign-in is approved and the post-sign-in vault pull has reported.
 *
 * `vaultSync` is absent until the pull finishes, so a `signedIn` status alone
 * is not the end of the wait: the screen shows "Syncing…" meanwhile, as the
 * TUI's `Syncing` state does. A failing poll is retried rather than ending the
 * wait — the daemon may be busy finishing the very sign-in being polled.
 */
export async function pollSignIn(
  fetchStatus: () => Promise<PlatformConnectionBody>,
  options: SignInPollOptions,
): Promise<SignInOutcome> {
  const sleep = options.sleep ?? ((ms: number) => new Promise(r => setTimeout(r, ms)));
  const now = options.now ?? Date.now;
  let phase: SignInPhase = 'waiting-for-approval';
  options.onPhase?.(phase);
  let deadline = now() + options.approvalTimeoutMs;
  let last: PlatformConnectionBody | null = null;

  for (;;) {
    if (options.isCancelled?.()) return { kind: 'cancelled', status: last };
    try {
      last = await fetchStatus();
    } catch {
      // Retried on the next tick; the bound still applies.
    }
    if (last?.signedIn) {
      if (last.vaultSync) return { kind: 'synced', status: last };
      if (phase !== 'syncing') {
        phase = 'syncing';
        options.onPhase?.(phase);
        deadline = now() + options.syncTimeoutMs;
      }
    }
    if (now() >= deadline) {
      return last?.signedIn
        ? { kind: 'signed-in', status: last }
        : { kind: 'expired', status: last };
    }
    await sleep(options.intervalMs);
  }
}

// ---- Agent step ------------------------------------------------------------

/** How one agent row renders and what it offers. */
export interface AgentRowView {
  badge: string;
  badgeClass: string;
  /** Can be checked (installed and holding a credential). */
  selectable: boolean;
  /** Offers "Import Credentials". */
  canImport: boolean;
  /** Offers "Authenticate" (provider web login). */
  canAuthenticate: boolean;
}

/** Whether Agent Harbor already holds this agent's credential. */
export function isAlreadySynced(agent: AgentStatusBody): boolean {
  return (
    agent.already_synced === true ||
    agent.credential_source === 'vault-synced' ||
    agent.credential_source === 'local-registry'
  );
}

/**
 * The row for `agent` (§ GUI Step 6, "Status Indicators" and "Action Buttons").
 *
 * Import is offered only for a credential found in a local system location
 * (`system-importable`) — never for one the vault or the registry already
 * holds, and never for an agent with nothing to import. Authenticate is
 * offered to every installed agent Agent Harbor does not hold a credential
 * for.
 *
 * A `system-importable` agent is reported `authenticated` (its own login
 * works) but is not in Agent Harbor's registry, which is what the spec's
 * "Not authenticated" badge means. It can be selected, as any agent whose
 * login works could be before, but it is not pre-selected: importing it is
 * the step that makes it Agent Harbor's.
 */
export function agentRowView(agent: AgentStatusBody): AgentRowView {
  const unauthenticated = (selectable: boolean, canImport: boolean): AgentRowView => ({
    badge: 'Not authenticated',
    badgeClass: 'status-not-authenticated',
    selectable,
    canImport,
    canAuthenticate: true,
  });
  const held = (badge: string, badgeClass: string): AgentRowView => ({
    badge,
    badgeClass,
    selectable: true,
    canImport: false,
    canAuthenticate: false,
  });

  if (!agent.installed) {
    return {
      badge: 'Not installed',
      badgeClass: 'status-not-installed',
      selectable: false,
      canImport: false,
      canAuthenticate: false,
    };
  }
  if (agent.credential_source === 'vault-synced') {
    return held('Synced from Vault ✓', 'status-synced');
  }
  if (isAlreadySynced(agent)) return held('Authenticated ✓', 'status-authenticated');
  if (agent.credential_source === 'system-importable') {
    return unauthenticated(agent.authenticated, true);
  }
  // A server that predates `credential_source` reports only `authenticated`.
  if (agent.authenticated) return held('Authenticated ✓', 'status-authenticated');
  return unauthenticated(false, false);
}

/**
 * The agents ticked when the agent step opens: what the saved configuration
 * selected, plus every agent Agent Harbor already holds a credential for
 * (§ GUI Step 6 Behavior 2), limited to agents that can be selected.
 *
 * `savedByThisRun` is set when `saved` is the selection this run's own agent
 * step already confirmed (the user went Back to it). That selection is the
 * user's answer and stands as it is: re-ticking a synced agent they unticked
 * would undo a choice they made, which § GUI Step 6 Behavior 3 rules out.
 */
export function initialAgentSelection(
  agents: readonly AgentStatusBody[],
  saved: readonly string[],
  savedByThisRun = false,
): Set<string> {
  const selectable = new Set(agents.filter(a => agentRowView(a).selectable).map(a => a.name));
  const selected = new Set(saved.filter(name => selectable.has(name)));
  if (savedByThisRun) return selected;
  for (const agent of agents) {
    if (selectable.has(agent.name) && isAlreadySynced(agent)) selected.add(agent.name);
  }
  return selected;
}

/**
 * The selection after the agent list is re-read (an import, an
 * authentication, or a sign-in that pulled the vault).
 *
 * The user's choices stand: a ticked agent stays ticked while it can be, and an
 * agent they unticked stays unticked even though it is synced. Only an agent
 * that became synced in this re-read is newly ticked — the TUI's
 * `settle_connect` rule.
 */
export function mergeAgentSelection(
  previous: readonly AgentStatusBody[],
  next: readonly AgentStatusBody[],
  selected: ReadonlySet<string>,
): Set<string> {
  const wasSynced = new Set(previous.filter(isAlreadySynced).map(a => a.name));
  const out = new Set<string>();
  for (const agent of next) {
    if (!agentRowView(agent).selectable) continue;
    if (selected.has(agent.name)) out.add(agent.name);
    else if (isAlreadySynced(agent) && !wasSynced.has(agent.name)) out.add(agent.name);
  }
  return out;
}

// ---- Browser step ----------------------------------------------------------

/** One local browser profile as the browser step offers it. */
export interface BrowserProfileOffer {
  profile: BrowserProfileBody;
  /** `Google Chrome / Default`. */
  label: string;
  /** Services with a local session the vault does not hold: what migrates. */
  unsynced: string[];
  /** Services with a local session the vault already holds: noted, skipped. */
  synced: string[];
}

/** The profiles worth offering: those with at least one unsynced session. */
export function browserProfilesToOffer(
  profiles: readonly BrowserProfileBody[],
): BrowserProfileOffer[] {
  const offers: BrowserProfileOffer[] = [];
  for (const profile of profiles) {
    const withCookies = profile.services.filter(s => s.has_cookies);
    const unsynced = withCookies.filter(s => !s.already_synced).map(s => s.service);
    if (unsynced.length === 0) continue;
    offers.push({
      profile,
      label: `${profile.browser_name} / ${profile.profile_name}`,
      unsynced,
      synced: withCookies.filter(s => s.already_synced).map(s => s.service),
    });
  }
  return offers;
}

/**
 * Whether the browser step has anything to ask (§ GUI Step 7 trigger): some
 * profile holds a session with `has_cookies && !already_synced`.
 */
export function hasUnsyncedBrowserServices(profiles: readonly BrowserProfileBody[]): boolean {
  return browserProfilesToOffer(profiles).length > 0;
}

/** `(Claude already synced from vault ✓)`, the TUI's note, or `null`. */
export function syncedServicesNote(offer: BrowserProfileOffer): string | null {
  if (offer.synced.length === 0) return null;
  return `(${offer.synced.join(', ')} already synced from vault ✓)`;
}

/**
 * The `profile_paths` `POST /api/onboard/migrate-cookies` is sent: the chosen
 * profiles that are still on offer. A profile whose every session is synced is
 * never sent, whatever was chosen; the backend migrates only the unsynced
 * services of the ones that are.
 */
export function migrationRequestPaths(
  offers: readonly BrowserProfileOffer[],
  chosen: ReadonlySet<string>,
): string[] {
  return offers.map(o => o.profile.profile_path).filter(path => chosen.has(path));
}

// ---- Completion screen -----------------------------------------------------

/**
 * The completion screen's account lines (§ GUI Step 9 "Account & Vault"):
 * who is signed in and what the vault pull brought, or why it did not.
 * Empty for a machine that is not signed in.
 */
export function completionAccountLines(connection: PlatformConnectionBody | undefined): string[] {
  if (!connection?.signedIn) return [];
  const who = connection.account ?? connection.server;
  const sync = connection.vaultSync;
  if (!sync) return [who];
  const lines: string[] = [];
  const pulled = sync.syncedAgents.length > 0 || sync.syncedBrowserProfiles.length > 0;
  if (pulled || (sync.synced && !sync.error)) {
    lines.push(
      `${who} (${countOf(sync.syncedAgents.length, 'agent credential')} & ` +
        `${countOf(sync.syncedBrowserProfiles.length, 'browser profile')} synced)`,
    );
  } else {
    lines.push(who);
  }
  if (sync.error) lines.push(`Vault not fully synced: ${sync.error}`);
  return lines;
}

/** The suffix after an agent on the completion screen. */
export function completionAgentSuffix(agent: AgentStatusBody | undefined): string {
  return agent?.credential_source === 'vault-synced' ? '(synced from vault)' : '(authenticated)';
}
