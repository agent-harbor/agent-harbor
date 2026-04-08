/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { _electron as electron, ElectronApplication, Frame, Page } from 'playwright';
import { app } from 'electron';
import { dirname, join } from 'path';
import {
  existsSync,
  mkdirSync,
  readdirSync,
  statSync,
  readFileSync,
  writeFileSync,
  rmSync,
} from 'fs';
import { fileURLToPath } from 'url';

const __dirname = dirname(fileURLToPath(import.meta.url));

export interface BrowserProfile {
  id: string;
  name: string;
  loginExpectations: {
    origins: string[];
    username?: string;
  };
  createdAt: Date;
  lastUsedAt?: Date;
}

export interface AutomationContext {
  shellPage: Page;
  webview: Frame;
}

/**
 * Electron-focused Playwright manager. We no longer launch Chromium directly;
 * all automation flows drive the packaged Electron app via Playwright's
 * `_electron` launcher, with the target pages loaded inside the automation
 * shell webview.
 */
export class PlaywrightManager {
  private electronApp: ElectronApplication | null = null;
  private profilesDir: string;

  constructor() {
    this.profilesDir = join(app.getPath('userData'), 'browser-profiles');
    this.ensureProfilesDir();
  }

  private ensureProfilesDir(): void {
    if (!existsSync(this.profilesDir)) {
      mkdirSync(this.profilesDir, { recursive: true });
    }
  }

  async ensureElectronApp(): Promise<ElectronApplication> {
    if (this.electronApp) return this.electronApp;

    const executablePath = resolveElectronExecutable();
    const entry = resolveElectronEntry();

    this.electronApp = await electron.launch({
      executablePath,
      args: [entry],
      env: {
        ...process.env,
        NODE_ENV: process.env.NODE_ENV || 'production',
      },
    });

    // Keep userData path aligned with profiles directory for Playwright-driven sessions.
    await this.electronApp.evaluate(({ app: electronApp }, userData) => {
      electronApp.setPath('userData', userData);
    }, this.profilesDir);

    return this.electronApp;
  }

  async createAutomationContext(startUrl: string, show = false): Promise<AutomationContext> {
    const appInstance = await this.ensureElectronApp();

    await appInstance.evaluate(
      (_electron, payload) => {
        const shell = (globalThis as any).automationShell;
        if (!shell) {
          throw new Error('automation shell not registered in main process');
        }
        return shell
          .ensureWindow({ show: payload.show })
          .then(() => shell.loadTarget(payload.startUrl));
      },
      { startUrl, show },
    );

    const shellPage = await waitForAutomationShellPage(appInstance);
    const webview = await attachToAutomationFrame(shellPage, startUrl);

    return { shellPage, webview };
  }

  async shutdown(): Promise<void> {
    if (this.electronApp) {
      await this.electronApp.close();
      this.electronApp = null;
    }
  }

  // Profile helpers remain for library consumers.
  async listProfiles(): Promise<BrowserProfile[]> {
    const profiles: BrowserProfile[] = [];

    try {
      const entries = readdirSync(this.profilesDir);

      for (const entry of entries) {
        const profilePath = join(this.profilesDir, entry);
        const stat = statSync(profilePath);

        if (stat.isDirectory()) {
          const metadataPath = join(profilePath, 'metadata.json');

          if (existsSync(metadataPath)) {
            try {
              const metadata = JSON.parse(readFileSync(metadataPath, 'utf8')) as BrowserProfile;
              profiles.push(metadata);
            } catch (error) {
              console.warn(`Failed to read profile metadata for ${entry}:`, error);
            }
          } else {
            profiles.push({
              id: entry,
              name: entry,
              loginExpectations: { origins: [] },
              createdAt: stat.birthtime,
              lastUsedAt: stat.mtime,
            });
          }
        }
      }
    } catch (error) {
      console.warn('Failed to list profiles:', error);
    }

    return profiles;
  }

  async createProfile(name: string, origins: string[] = []): Promise<BrowserProfile> {
    const profileId = `profile_${Date.now()}_${Math.random().toString(36).substr(2, 9)}`;
    const profilePath = join(this.profilesDir, profileId);

    if (!existsSync(profilePath)) {
      mkdirSync(profilePath, { recursive: true });
    }

    const profile: BrowserProfile = {
      id: profileId,
      name,
      loginExpectations: { origins },
      createdAt: new Date(),
    };

    const metadataPath = join(profilePath, 'metadata.json');
    writeFileSync(metadataPath, JSON.stringify(profile, null, 2));

    return profile;
  }

  async deleteProfile(profileId: string): Promise<boolean> {
    const profilePath = join(this.profilesDir, profileId);

    if (existsSync(profilePath)) {
      try {
        rmSync(profilePath, { recursive: true, force: true });
        return true;
      } catch (error) {
        console.error(`Failed to delete profile ${profileId}:`, error);
        return false;
      }
    }

    return false;
  }
}

function resolveElectronExecutable(): string {
  const repoRoot = process.env.AGENT_HARBOR_REPO_ROOT || join(__dirname, '..', '..', '..');
  const electronRoot = process.env.ELECTRON_APP_ROOT || join(repoRoot, 'electron-app');

  if (process.env.ELECTRON_EXECUTABLE && existsSync(process.env.ELECTRON_EXECUTABLE)) {
    return process.env.ELECTRON_EXECUTABLE;
  }

  const candidate = join(
    electronRoot,
    'node_modules',
    'electron',
    'dist',
    process.platform === 'darwin'
      ? 'Electron.app/Contents/MacOS/Electron'
      : process.platform === 'win32'
        ? 'electron.exe'
        : 'electron',
  );

  if (!existsSync(candidate)) {
    throw new Error(
      'Bundled Electron executable not found; run yarn install inside electron-app to fetch it.',
    );
  }

  return candidate;
}

function resolveElectronEntry(): string {
  const repoRoot = process.env.AGENT_HARBOR_REPO_ROOT || join(__dirname, '..', '..', '..');
  const electronRoot = process.env.ELECTRON_APP_ROOT || join(repoRoot, 'electron-app');
  const entry = process.env.ELECTRON_APP_ENTRY || join(electronRoot, 'dist-electron', 'index.js');

  if (!existsSync(entry)) {
    throw new Error(
      `Electron entry not found at ${entry}; build the app before running automation.`,
    );
  }

  return entry;
}

async function waitForAutomationShellPage(electronApp: ElectronApplication): Promise<Page> {
  const deadline = Date.now() + 6000;
  while (Date.now() < deadline) {
    const pages = electronApp.windows();
    for (const page of pages) {
      const title = await page.title().catch(() => '');
      if (title.includes('Agent Harbor Automation')) return page;
    }
    await new Promise(resolve => setTimeout(resolve, 100));
  }
  throw new Error('automation shell page not found');
}

async function attachToAutomationFrame(shellPage: Page, startUrl: string): Promise<Frame> {
  await shellPage.waitForSelector('#automation-webview', { state: 'attached', timeout: 5000 });
  await shellPage.evaluate(url => (window as any).loadAutomationTarget(url), startUrl);
  const webview = await shellPage.$('#automation-webview');
  if (!webview) throw new Error('automation webview element missing');

  // The webview creates a separate renderer process for its contents.
  // contentFrame() may return null until the guest process initializes.
  let frame = await webview.contentFrame();
  if (!frame) {
    const deadline = Date.now() + 10000;
    while (Date.now() < deadline) {
      await new Promise(resolve => setTimeout(resolve, 200));
      frame = await webview.contentFrame();
      if (frame) break;
    }
    if (!frame) throw new Error('automation webview content frame not ready after 10s');
  }

  await frame.waitForLoadState('domcontentloaded');
  return frame;
}

export const playwrightManager = new PlaywrightManager();
