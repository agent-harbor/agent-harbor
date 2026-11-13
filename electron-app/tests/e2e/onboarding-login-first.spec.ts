/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Login-First Onboarding M5: the Electron wizard, driven through its own
 * screens against a REAL `ah server`, signs in on Step 2, pulls the account's
 * vault, and skips what the vault provided.
 *
 * What is real:
 * - the `ah server` the wizard talks to (the binary the product ships), with
 *   its onboarding backend, in an isolated `HOME` / `AH_HOME`;
 * - the post-sign-in vault pull, its unlock, and the materialization of the
 *   pulled login into this machine's registry;
 * - the user's "other machine": a second isolated `AH_HOME` where the real
 *   `ah credentials init`, `mint --from-stdin` and `push` create the vault,
 *   seal a Claude Code login and a managed browser profile holding a Claude
 *   session into it, and upload the ciphertext;
 * - this machine's local Chrome profile (a Chromium `Cookies` database in the
 *   isolated `HOME`, holding a Claude and a ChatGPT session), which the
 *   server's own browser detection finds and its migration copies from;
 * - the Electron app, which opens the wizard by itself on first use.
 *
 * Stand-ins, and why each one:
 * - The platform's device-authorization endpoints and vault relay
 *   (`tests/helpers/vault-relay-stand-in.ts`). The real ones live in the
 *   commercial platform workspace behind Postgres and platform auth, and the
 *   real grant needs a human at a browser; the stand-in approves on the first
 *   poll and stores ciphertext blindly, which is all the relay ever does. The
 *   Rust suites use the same pair (`crates/ah-cli/tests/common/
 *   mock_vault_relay.rs`, `crates/ah-rest-server/tests/onboard_api_test.rs`).
 * - `claude-code` and `codex` shims on `PATH` that answer `--version`, so the
 *   agents count as installed without installing them; the credential the
 *   wizard reports for Claude Code is the one the vault pull materialized,
 *   and Codex's is a local `~/.codex/auth.json` the real detection finds.
 * - The Chromium cookie databases are written by this file (`node:sqlite`,
 *   the schema `ChromiumCookieStore` creates in
 *   `crates/browser-credentials-migration/src/chromium.rs`) instead of by a
 *   browser, as the Rust suites write them through that store: running
 *   Chrome to sign in to real AI services is neither hermetic nor possible
 *   without real accounts. The values are plaintext, which the store reads as
 *   a browser's unencrypted cookies.
 * - The shared wrapped vault key is copied from the other machine, the
 *   "share the wrapped UMK" second-device path the vault suites use, instead
 *   of a cross-device approval that needs both machines' humans.
 *
 * The browser step offers only the local ChatGPT session (the vault already
 * holds Claude's) and its migration keeps the vault's Claude session. The
 * step's omission when every session is synced is pinned by the `unit` test
 * of the same milestone
 * (`src/main/onboarding-wizard/__tests__/login-first-wizard.test.ts`).
 */

import {
  test,
  expect,
  _electron as electron,
  type ElectronApplication,
  type Locator,
  type Page,
} from '@playwright/test';
import path, { join } from 'path';
import { spawn } from 'child_process';
import {
  chmodSync,
  copyFileSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  realpathSync,
  rmSync,
  writeFileSync,
} from 'fs';
import { fileURLToPath } from 'url';
import { DatabaseSync } from 'node:sqlite';
import { resolveElectronExecutable } from '../helpers/electron-path';
import { ahServerLayout, spawnAhServer, type AhServer } from '../helpers/ah-server';
import { startVaultRelayStandIn, type VaultRelayStandIn } from '../helpers/vault-relay-stand-in';
import { closeElectronApp, ELECTRON_LAUNCH_TIMEOUT_MS } from '../helpers/electron-lifecycle';

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);

const ciChromiumArgs = process.env.CI
  ? ['--no-sandbox', '--disable-gpu', '--disable-dev-shm-usage', '--no-zygote']
  : [];

const VAULT_PASSPHRASE = 'login-first-gui-passphrase';
/** An invented token with the real `sk-ant-oat01-` setup-token shape. */
const CLAUDE_SETUP_TOKEN = 'sk-ant-oat01-login-first-gui-0123456789abcdef';
/** The Claude session the vault holds, and the two the local browser holds. */
const VAULT_CLAUDE_SESSION = 'sk-ant-sid01-from-the-vault';
const LOCAL_CLAUDE_SESSION = 'sk-ant-sid01-from-the-local-browser';
const LOCAL_CHATGPT_SESSION = 'local-chatgpt-session-token';
/** How long the sign-in, the vault pull and the re-read may take together. */
const SIGN_IN_AND_SYNC_MS = 120_000;

/** Where the built `ah` binary lives (the same resolution as `ah-server.ts`). */
function ahBinary(): string {
  if (process.env.AH_BIN) return process.env.AH_BIN;
  const target = process.env.CARGO_TARGET_DIR;
  if (target) return join(target, 'debug', 'ah');
  return join(process.cwd(), '..', 'target', 'debug', 'ah');
}

/** Seconds between 1601-01-01 and 1970-01-01: the Chromium cookie epoch. */
const CHROMIUM_EPOCH_OFFSET_SECONDS = 11_644_473_600;

interface SessionCookie {
  domain: string;
  name: string;
  value: string;
}

/**
 * Write `cookies` as persistent, secure session cookies valid for a day into
 * the Chromium `Cookies` database of the profile `dir`, with the schema
 * `ChromiumCookieStore::initialize_schema` creates and the row shape its
 * `write_cookies` writes for a plaintext cookie.
 */
function writeChromiumCookies(dir: string, cookies: SessionCookie[]): void {
  mkdirSync(dir, { recursive: true });
  const db = new DatabaseSync(join(dir, 'Cookies'));
  try {
    db.exec(`
      CREATE TABLE IF NOT EXISTS cookies (
        creation_utc INTEGER NOT NULL,
        host_key TEXT NOT NULL,
        top_frame_site_key TEXT NOT NULL DEFAULT '',
        name TEXT NOT NULL,
        value TEXT NOT NULL DEFAULT '',
        encrypted_value BLOB NOT NULL DEFAULT x'',
        path TEXT NOT NULL DEFAULT '/',
        expires_utc INTEGER NOT NULL DEFAULT 0,
        is_secure INTEGER NOT NULL DEFAULT 0,
        is_httponly INTEGER NOT NULL DEFAULT 0,
        last_access_utc INTEGER NOT NULL DEFAULT 0,
        has_expires INTEGER NOT NULL DEFAULT 1,
        is_persistent INTEGER NOT NULL DEFAULT 1,
        priority INTEGER NOT NULL DEFAULT 1,
        samesite INTEGER NOT NULL DEFAULT -1,
        source_scheme INTEGER NOT NULL DEFAULT 0,
        source_port INTEGER NOT NULL DEFAULT -1,
        last_update_utc INTEGER NOT NULL DEFAULT 0,
        source_type INTEGER NOT NULL DEFAULT 0,
        has_cross_site_ancestor INTEGER NOT NULL DEFAULT 0,
        UNIQUE (host_key, top_frame_site_key, name, path, source_scheme, source_port)
      );
      CREATE TABLE IF NOT EXISTS meta (key TEXT NOT NULL UNIQUE, value TEXT);
      INSERT OR IGNORE INTO meta (key, value) VALUES ('version', '24');
      INSERT OR IGNORE INTO meta (key, value) VALUES ('last_compatible_version', '24');
    `);
    const now = Math.floor(Date.now() / 1000);
    const chromium = (unix: number) => (unix + CHROMIUM_EPOCH_OFFSET_SECONDS) * 1_000_000;
    const insert = db.prepare(`
      INSERT INTO cookies (
        creation_utc, host_key, name, value, path, expires_utc, is_secure,
        is_httponly, last_access_utc, has_expires, is_persistent, samesite,
        source_scheme, source_port, last_update_utc
      ) VALUES (?, ?, ?, ?, '/', ?, 1, 1, ?, 1, 1, 1, 2, 443, ?)
    `);
    for (const cookie of cookies) {
      insert.run(
        chromium(now),
        cookie.domain,
        cookie.name,
        cookie.value,
        chromium(now + 86_400),
        chromium(now),
        chromium(now),
      );
    }
  } finally {
    db.close();
  }
}

/** The values of the cookies for `domain` in the Chromium profile `dir`. */
function chromiumCookieValues(dir: string, domain: string): string[] {
  const network = join(dir, 'Network', 'Cookies');
  const db = new DatabaseSync(existsSync(network) ? network : join(dir, 'Cookies'), {
    readOnly: true,
  });
  try {
    const rows = db
      .prepare('SELECT value FROM cookies WHERE host_key IN (?, ?) ORDER BY value')
      .all(domain, domain.replace(/^\./, '')) as Array<{ value: string }>;
    return rows.map(row => row.value);
  } finally {
    db.close();
  }
}

const CLAUDE_COOKIE = { domain: '.claude.ai', name: 'sessionKey' };
const CHATGPT_COOKIE = { domain: '.chatgpt.com', name: '__Secure-next-auth.session-token' };

/** Everything one run writes, so a failure can name it. */
class RunLog {
  private lines: string[] = [];
  constructor(readonly file: string) {}
  record(line: string): void {
    this.lines.push(line);
    writeFileSync(this.file, this.lines.join('\n') + '\n');
  }
  where(): string {
    const size = existsSync(this.file) ? readFileSync(this.file).length : 0;
    return `log: ${this.file} (${size} bytes)`;
  }
}

/**
 * The user's other machine: create its vault, seal a Claude Code setup-token
 * login into it, and push it to the relay — each through the real `ah` CLI.
 * Returns that machine's credentials directory, whose wrapped UMK this
 * machine shares.
 */
async function sealAndPushFromAnotherMachine(
  root: string,
  relay: VaultRelayStandIn,
  log: RunLog,
): Promise<string> {
  const ahHome = join(root, 'other-machine');
  mkdirSync(ahHome, { recursive: true });
  const env: Record<string, string> = {
    ...(process.env as Record<string, string>),
    HOME: ahHome,
    AH_HOME: ahHome,
    XDG_CONFIG_HOME: join(ahHome, '.config'),
    XDG_DATA_HOME: join(ahHome, '.local', 'share'),
    XDG_STATE_HOME: join(ahHome, '.local', 'state'),
    // A push seals every managed browser profile it finds: never the runner's.
    AGENT_BROWSER_PROFILES_DIR: join(ahHome, 'browser-profiles'),
    AH_VAULT_PASSPHRASE: VAULT_PASSPHRASE,
  };
  delete env.AH_REMOTE_SERVER;
  delete env.AH_REST_BASE_URL;

  // Asynchronous on purpose: the relay these commands talk to runs in this
  // very process, and a synchronous spawn would stop it from answering.
  const run = (args: string[], input = ''): Promise<string> =>
    new Promise((resolve, reject) => {
      const child = spawn(ahBinary(), args, { env, stdio: ['pipe', 'pipe', 'pipe'] });
      let stdout = '';
      let stderr = '';
      child.stdout.on('data', chunk => (stdout += chunk));
      child.stderr.on('data', chunk => (stderr += chunk));
      const timer = setTimeout(() => child.kill('SIGKILL'), 120_000);
      child.on('error', reject);
      child.on('close', code => {
        clearTimeout(timer);
        log.record(`== other machine: ah ${args.join(' ')} -> ${code}\n${stdout}\n${stderr}`);
        if (code === 0) resolve(stdout);
        else reject(new Error(`ah ${args.join(' ')} failed (${code}); ${log.where()}`));
      });
      child.stdin.end(input);
    });

  await run(['credentials', 'init', '--device-name', 'other-machine']);
  await run(
    ['credentials', 'mint', '--provider', 'claude', '--account', 'work', '--from-stdin'],
    `${CLAUDE_SETUP_TOKEN}\n`,
  );
  // The managed browser profile `default`, signed in to Claude: the push
  // below seals it into the vault beside the login.
  const managed = join(env.AGENT_BROWSER_PROFILES_DIR, 'default');
  mkdirSync(managed, { recursive: true });
  const created = new Date().toISOString();
  writeFileSync(
    join(managed, 'metadata.json'),
    // `ProfileMetadata` (`crates/agent-browser-profiles`), camelCase on disk.
    JSON.stringify({
      schemaVersion: 2,
      profileName: 'default',
      createdAt: created,
      updatedAt: created,
      createdBy: ['onboarding-login-first-e2e'],
    }),
  );
  writeChromiumCookies(join(managed, 'browsers', 'chromium', 'Default'), [
    { ...CLAUDE_COOKIE, value: VAULT_CLAUDE_SESSION },
  ]);
  // The platform session `ah login` would have written, for the relay.
  const vaultDir = join(ahHome, 'credentials', 'vault');
  writeFileSync(
    join(vaultDir, 'session.json'),
    JSON.stringify({
      sessions: {
        [relay.url]: {
          server: relay.url,
          access_token: 'other-machine-access-token',
          refresh_token: 'other-machine-refresh-token',
        },
      },
    }),
  );
  await run(['credentials', '--json', 'push', '--server', relay.url]);
  return join(ahHome, 'credentials');
}

/** An executable that answers `--version`, standing in for an installed agent. */
function writeAgentShim(file: string): void {
  writeFileSync(file, "#!/bin/sh\necho 'shim 1.0.0'\n");
  chmodSync(file, 0o755);
}

/**
 * The GUI's profile under `guiRoot`. The app derives its `userData` from
 * `AH_HOME` when set (`src/main/index.ts`), so both name the same directory.
 */
function guiUserData(guiRoot: string): string {
  return join(guiRoot, '.config', 'agent-harbor-gui');
}

async function launchApp(guiRoot: string, server: AhServer): Promise<ElectronApplication> {
  return electron.launch({
    executablePath: resolveElectronExecutable(),
    args: [
      path.join(__dirname, '../../dist-electron/index.js'),
      `--user-data-dir=${guiUserData(guiRoot)}`,
      ...ciChromiumArgs,
    ],
    timeout: ELECTRON_LAUNCH_TIMEOUT_MS,
    env: {
      ...process.env,
      // The GUI's own profile, deliberately not the server's: a profile the
      // GUI has never seen, so the wizard opens.
      AH_HOME: guiRoot,
      NODE_ENV: 'test',
      WEBUI_URL: server.url,
    },
  });
}

/** The wizard window once it opens, or `null` if none opens within `ms`. */
async function wizardWindow(app: ElectronApplication, ms: number): Promise<Page | null> {
  const deadline = Date.now() + ms;
  while (Date.now() < deadline) {
    const found = app.windows().find(w => w.url().includes('onboarding'));
    if (found) return found;
    await new Promise(resolve => setTimeout(resolve, 250));
  }
  return null;
}

/**
 * Click through the DOM. Playwright's rAF-based stability check does not
 * converge in Electron secondary windows (see `onboarding-wizard.spec.ts`), so
 * the element is awaited visible and enabled first and then clicked directly.
 */
async function domClick(locator: Locator): Promise<void> {
  await expect(locator).toBeVisible();
  await expect(locator).toBeEnabled();
  await locator.evaluate((el: HTMLElement) => el.click());
}

async function getJson(url: string): Promise<any> {
  const response = await fetch(url);
  expect(response.ok, `GET ${url}: ${response.status}`).toBe(true);
  return response.json();
}

test.describe('Login-First Onboarding M5 — the Electron wizard against a real server', () => {
  let root: string;
  let relay: VaultRelayStandIn;
  let server: AhServer;
  let log: RunLog;

  /** This machine's local Chrome profile, in the server's isolated `HOME`. */
  const localChrome = () => join(ahServerLayout(root).home, '.config', 'google-chrome', 'Default');
  /** This machine's managed browser profile, where a pull or migration lands. */
  const managedChromium = () =>
    join(root, 'browser-profiles', 'default', 'browsers', 'chromium', 'Default');

  test.beforeAll(async () => {
    // Short and canonical, as `spawnAhServer` requires of its root.
    root = realpathSync(mkdtempSync(join('/tmp', 'ah-m5-')));
    log = new RunLog(join(root, 'run.log'));
    relay = await startVaultRelayStandIn();
    const otherCredentials = await sealAndPushFromAnotherMachine(root, relay, log);
    // The account object (and the credential object it points at), and the
    // sealed browser profile.
    const relayed = [...relay.objects().keys()];
    expect(relayed, `the login must reach the relay; ${log.where()}`).toContain('acct_work_claude');
    // `browser_profile_object_id("default")`: `acct/default/browser-profile`, sanitized.
    expect(relayed, `the browser profile must reach the relay; ${log.where()}`).toContain(
      'acct_default_browser-profile',
    );

    // This machine: Claude Code installed with no login, Codex installed with
    // a local login to import, a local Chrome profile holding a Claude and a
    // ChatGPT session, and the account's vault key (shared with the other
    // machine) holding nothing yet.
    const { home, ahHome } = ahServerLayout(root);
    const bin = join(root, 'bin');
    for (const dir of [home, ahHome, bin, join(ahHome, 'credentials', 'vault')]) {
      mkdirSync(dir, { recursive: true });
    }
    writeAgentShim(join(bin, 'claude-code'));
    writeAgentShim(join(bin, 'codex'));
    mkdirSync(join(home, '.codex'), { recursive: true });
    writeFileSync(join(home, '.codex', 'auth.json'), '{}');
    writeChromiumCookies(localChrome(), [
      { ...CLAUDE_COOKIE, value: LOCAL_CLAUDE_SESSION },
      { ...CHATGPT_COOKIE, value: LOCAL_CHATGPT_SESSION },
    ]);
    copyFileSync(
      join(otherCredentials, 'vault', 'umk.json'),
      join(ahHome, 'credentials', 'vault', 'umk.json'),
    );

    server = await spawnAhServer(
      {
        PATH: `${bin}:${process.env.PATH ?? ''}`,
        XDG_CONFIG_HOME: join(home, '.config'),
        XDG_DATA_HOME: join(home, '.local', 'share'),
        XDG_STATE_HOME: join(home, '.local', 'state'),
        AGENT_BROWSER_PROFILES_DIR: join(root, 'browser-profiles'),
        // The pull runs on the server's sign-in task, with no terminal to
        // prompt on: the passphrase reaches the unlock through the environment.
        AH_VAULT_PASSPHRASE: VAULT_PASSPHRASE,
        // The server this machine signs in to; the wizard's server field
        // defaults to it.
        AH_REMOTE_SERVER: relay.url,
      },
      { root },
    );
  });

  test.afterAll(async () => {
    server?.kill();
    await relay?.close();
    if (root && !process.env.AH_KEEP_TEST_DIRS) rmSync(root, { recursive: true, force: true });
  });

  test('e2e onboarding flow auto-launches on first use and skips vault-synced credentials', async () => {
    test.setTimeout(2 * ELECTRON_LAUNCH_TIMEOUT_MS + SIGN_IN_AND_SYNC_MS + 120_000);

    const before = await getJson(`${server.url}/api/onboard/status`);
    log.record(`== status before\n${JSON.stringify(before, null, 2)}`);
    expect(before.onboarding_completed, 'a machine that never onboarded').toBe(false);
    expect(before.platformConnection?.signedIn).toBe(false);
    const claudeBefore = before.agents.find((a: any) => a.name === 'claude-code');
    expect(claudeBefore, `claude-code must be detected; ${log.where()}`).toMatchObject({
      installed: true,
      already_synced: false,
      credential_source: 'none',
    });
    expect(before.agents.find((a: any) => a.name === 'codex')).toMatchObject({
      installed: true,
      already_synced: false,
      credential_source: 'system-importable',
    });
    const profilesBefore = await getJson(`${server.url}/api/onboard/browser-profiles`);
    log.record(`== browser profiles before\n${JSON.stringify(profilesBefore, null, 2)}`);
    expect(
      profilesBefore.profiles.flatMap((p: any) =>
        p.services
          .filter((s: any) => s.has_cookies && !s.already_synced)
          .map((s: any) => s.service),
      ),
      `the local Chrome sessions must be detected; ${log.where()}`,
    ).toEqual(expect.arrayContaining(['Claude', 'ChatGPT']));

    const guiRoot = join(root, 'gui');
    mkdirSync(guiUserData(guiRoot), { recursive: true });

    let app = await launchApp(guiRoot, server);
    try {
      // First use: the wizard opens by itself.
      const page = await wizardWindow(app, 60_000);
      expect(page, 'the wizard must open on first use without being asked').not.toBeNull();
      const wizard = page!;
      wizard.on('pageerror', err => log.record(`[wizard error] ${err}`));
      const progress = wizard.getByTestId('wizard-progress');

      await expect(wizard.locator('text=Welcome to Agent Harbor')).toBeVisible({ timeout: 30_000 });
      await expect(progress).toHaveText('Step 1 of 6');
      await domClick(wizard.locator('button:has-text("Get Started")'));

      // Step 2 is the connect step, ahead of everything that asks about
      // credentials.
      await expect(wizard.getByTestId('connect-account-screen')).toBeVisible();
      await expect(progress).toHaveText('Step 2 of 6');
      await domClick(wizard.getByTestId('connect-sign-in'));

      // The grant is approved at once; the wizard polls the sign-in status
      // until the vault pull reports, then shows what it brought.
      const confirmation = wizard.getByTestId('connect-confirmation');
      await expect(confirmation).toBeVisible({ timeout: SIGN_IN_AND_SYNC_MS });
      await expect(wizard.getByTestId('connect-signed-in')).toContainText(
        `Signed in as ${relay.account}`,
      );
      await expect(wizard.getByTestId('connect-vault-sync')).toContainText(
        'Synced 1 agent credential (Claude Code) and 1 browser profile from your vault.',
      );
      await expect(wizard.getByTestId('connect-vault-sync-warning')).toHaveCount(0);
      // Connect kept its number through its own sign-in, and the recomputed
      // plan is final: run modes, agents, the browser step (the local ChatGPT
      // session is still not in the vault), completion.
      await expect(progress).toHaveText('Step 2 of 6');

      const signInStatus = await getJson(`${server.url}/api/onboard/sign-in/status`);
      log.record(`== sign-in status\n${JSON.stringify(signInStatus, null, 2)}`);
      expect(signInStatus.vaultSync?.syncedAgents).toEqual(['claude-code']);
      await domClick(wizard.getByTestId('connect-continue'));

      // Step 3: run modes. Declined, so the run registers no login item and
      // enrolls nothing; neither is what this test is about.
      await expect(wizard.getByTestId('run-modes-screen')).toBeVisible();
      await expect(progress).toHaveText('Step 3 of 6');
      for (const mode of ['autostart', 'acceptRemoteTasks']) {
        const toggle = wizard.getByTestId(`mode-${mode}-toggle`);
        if ((await toggle.isEnabled()) && (await toggle.isChecked())) {
          await toggle.evaluate((el: HTMLInputElement) => el.click());
          await expect(toggle).not.toBeChecked();
        }
      }
      await domClick(wizard.getByTestId('run-modes-continue'));

      // Step 4: the agent the vault provided is badged, pre-selected and not
      // offered an import or a sign-in.
      await expect(wizard.locator('text=Set up your coding agents')).toBeVisible();
      await expect(progress).toHaveText('Step 4 of 6');
      await expect(wizard.getByTestId('agent-badge-claude-code')).toHaveText('Synced from Vault ✓');
      await expect(wizard.locator('#agent-claude-code')).toBeChecked();
      await expect(wizard.getByTestId('agent-import-claude-code')).toHaveCount(0);
      await expect(wizard.getByTestId('agent-authenticate-claude-code')).toHaveCount(0);
      // Codex has only a local login: offered its import, not pre-selected.
      await expect(wizard.getByTestId('agent-badge-codex')).toHaveText('Not authenticated');
      await expect(wizard.getByTestId('agent-import-codex')).toBeVisible();
      await expect(wizard.locator('#agent-codex')).not.toBeChecked();
      await expect(wizard.getByTestId('agent-selected-count')).toHaveText('1 agent selected');
      // Continue with no click on any checkbox: the pre-selection alone is a
      // valid answer, and without it the button would be disabled.
      await domClick(wizard.locator('.wizard-footer button.btn-primary:has-text("Continue")'));

      // Step 5: only the ChatGPT session is offered; Claude's is noted as
      // already synced. Nothing is chosen up front.
      await expect(wizard.getByTestId('browser-migration-screen')).toBeVisible();
      await expect(progress).toHaveText('Step 5 of 6');
      const chromeRow = wizard.getByTestId('browser-profile-Google Chrome-Default');
      await expect(chromeRow.getByTestId('browser-unsynced-services')).toHaveText('ChatGPT');
      await expect(chromeRow.getByTestId('browser-synced-note')).toHaveText(
        '(Claude already synced from vault ✓)',
      );
      const chromeBox = chromeRow.locator('input[type="checkbox"]');
      await expect(chromeBox).not.toBeChecked();
      await expect(wizard.getByTestId('browser-migration-migrate')).toBeDisabled();
      await chromeBox.evaluate((el: HTMLInputElement) => el.click());
      await domClick(wizard.getByTestId('browser-migration-migrate'));
      await expect(wizard.getByTestId('browser-migration-summary')).toContainText(
        'Migrated 1 cookie.',
        { timeout: 60_000 },
      );
      await expect(wizard.getByTestId('browser-migration-error')).toHaveCount(0);
      // The step keeps its number after its own migration synced what it offered.
      await expect(progress).toHaveText('Step 5 of 6');
      await domClick(wizard.getByTestId('browser-migration-continue'));

      // Completion reports the vault.
      await expect(wizard.getByTestId('completion-screen')).toBeVisible();
      await expect(progress).toHaveText('Step 6 of 6');
      await expect(wizard.getByTestId('completion-account')).toContainText(
        `${relay.account} (1 agent credential & 1 browser profile synced)`,
      );
      await expect(wizard.getByTestId('completion-agents')).toContainText(
        'Claude Code (synced from vault)',
      );
      await domClick(wizard.getByTestId('completion-close'));
      await expect.poll(() => wizard.isClosed(), { timeout: 30_000 }).toBe(true);
    } finally {
      await closeElectronApp(app);
    }

    // The server recorded completion and the selection, and the pulled login
    // is this machine's.
    const after = await getJson(`${server.url}/api/onboard/status`);
    log.record(`== status after\n${JSON.stringify(after, null, 2)}`);
    expect(after.onboarding_completed, `completion must persist; ${log.where()}`).toBe(true);
    // On disk, where the CLI's first-use trigger reads it.
    const config = readFileSync(join(ahServerLayout(root).ahHome, 'config.toml'), 'utf8');
    expect(config, 'config.toml must record the completion').toMatch(
      /\[onboarding\][^[]*\bcompleted\s*=\s*true/,
    );
    expect(after.current_config?.agents).toEqual(['claude-code']);
    expect(after.agents.find((a: any) => a.name === 'claude-code')).toMatchObject({
      authenticated: true,
      already_synced: true,
      credential_source: 'vault-synced',
    });
    // The managed profile kept the vault's Claude session (the migration
    // skipped the local one) and gained the local ChatGPT session.
    expect(chromiumCookieValues(managedChromium(), CLAUDE_COOKIE.domain)).toEqual([
      VAULT_CLAUDE_SESSION,
    ]);
    expect(chromiumCookieValues(managedChromium(), CHATGPT_COOKIE.domain)).toEqual([
      LOCAL_CHATGPT_SESSION,
    ]);
    const profilesAfter = await getJson(`${server.url}/api/onboard/browser-profiles`);
    log.record(`== browser profiles after\n${JSON.stringify(profilesAfter, null, 2)}`);
    expect(
      profilesAfter.profiles.flatMap((p: any) =>
        p.services.filter((s: any) => s.has_cookies && !s.already_synced),
      ),
      'every local session is now held',
    ).toEqual([]);

    const store = JSON.parse(
      readFileSync(join(guiUserData(guiRoot), 'agent-harbor-gui.json'), 'utf8'),
    );
    expect(store['onboarding.wizard']?.completed ?? store.onboarding?.wizard?.completed).toBe(true);

    // The next launch goes straight to the app.
    app = await launchApp(guiRoot, server);
    try {
      expect(
        await wizardWindow(app, 10_000),
        'a completed onboarding must not open the wizard again',
      ).toBeNull();
    } finally {
      await closeElectronApp(app);
    }
  });
});
