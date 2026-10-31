/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { app, BrowserWindow, ipcMain, shell } from 'electron';
import { join, dirname, resolve } from 'path';
import { appendFileSync, lstatSync, mkdirSync, rmSync } from 'fs';
import { fileURLToPath } from 'url';
import Store from 'electron-store';
import { automationShell } from './browser-automation/automation-shell';
import { resolveManagedAutomationUserDataDir, startAutomationRpcServer } from './automation-rpc';
import { AutomationStdioLink, installAutomationCrashHandlers } from './automation-stdio';
import {
  startAhWebui,
  stopAhWebui,
  onStatusUpdate,
  getWebuiStatus,
  getWebuiUrl,
  requestRestartAhWebui,
  getAhBinaryPath,
} from './ah-webui-subprocess';
import { createTrayFeedbackFeed } from './tray-feedback-feed';
import { ensureBackgroundProcessRunning } from './background-process';
import { appFeedbackEntries, feedbackNotification, LAUNCHER_CHANNEL } from './tray-activity';
import {
  getWebuiConfig,
  getWebuiConfigValue,
  setWebuiConfigValue,
  resetWebuiConfig,
  getShortcutsConfig,
  getGuiConfig,
  onGuiConfigChange,
  type WebuiConfig,
} from './config';
import { registerGlobalShortcuts, unregisterGlobalShortcuts } from './shortcuts';
import {
  parseAgentHarborUrl,
  getWebuiRoute,
  ACCOUNT_LIMITS_ROUTE,
  PROTOCOL_SCHEME,
  type TaskUrlAction,
} from './protocol-handler';
import {
  showWebuiCrashNotification,
  showWebuiRestartNotification,
  showWebuiErrorNotification,
  setupNotificationIpcHandlers,
  showNotification,
} from './notifications';
// These imports are commented out because they're replaced by the onboarding wizard
// import { checkAndPromptForCliSymlink } from './cli-symlink';
// import { checkAndActivateFskitExtension } from './fskit-extension';
// import { checkAndPromptForDaemonInstall } from './daemon-installer';
// import { buildInfo, longVersionString } from './build-info';
// NOTE: wizard-window is imported dynamically after userData is set (see below)
import { createApplicationMenu } from './menu';
import { routeWindowOpensToBrowser } from './external-links';
import {
  guiTokenWithWebuiUrlEnabled,
  installDaemonAuthorization,
  obtainGuiCredential,
  type GuiCredential,
} from './daemon-ui-token';
import { AccountLimitsEventFeed, AccountLimitsNotifier } from './account-limits-notifications';

// Expose automation shell for Playwright-driven automation (used by JS driver)
(globalThis as any).automationShell = automationShell;

// ES module equivalent of __dirname
const __dirname = dirname(fileURLToPath(import.meta.url));

// Check for automation mode flag
// When --automation-mode is present, the app runs as an RPC server over stdio
// and does not create the normal GUI window.
const isAutomationMode = process.argv.includes('--automation-mode');
const isTestMode = process.env.NODE_ENV === 'test' || process.env.PLAYWRIGHT_TEST === '1';

// Check for custom user data directory (used in tests)
const userDataDirArg = process.argv.find(arg => arg.startsWith('--user-data-dir='));
if (userDataDirArg) {
  const userDataPath = userDataDirArg.split('=')[1];
  app.setPath('userData', userDataPath);
  // Write to stderr to ensure it's captured (stdout might not be connected yet)
  process.stderr.write(`[main] Set userData path to: ${userDataPath}\n`);
}

// ============================================================================
// Protocol Handler Registration (M4)
// ============================================================================
// Register the app as the default handler for agent-harbor:// URLs.
// This must be done early, before the app is ready, and is skipped in automation mode.
// @see https://www.electronjs.org/docs/latest/tutorial/launch-app-from-url-in-another-app

if (!isAutomationMode && !isTestMode) {
  // In development mode (process.defaultApp is true), we need to pass the script path
  // to Electron so that when the protocol is invoked, it runs the correct entry point.
  // In production (packaged app), we can register without extra arguments.
  if (process.defaultApp) {
    // Dev mode on Windows requires passing the script path as an argument
    if (process.argv.length >= 2) {
      app.setAsDefaultProtocolClient(PROTOCOL_SCHEME, process.execPath, [resolve(process.argv[1])]);
    }
  } else {
    // Production: simple registration
    app.setAsDefaultProtocolClient(PROTOCOL_SCHEME);
  }

  console.log(`[main] Registered as default protocol handler for ${PROTOCOL_SCHEME}://`);
} else if (isTestMode) {
  console.log(`[main] Skipping ${PROTOCOL_SCHEME}:// protocol registration in test mode`);
}

// ============================================================================
// Single Instance Lock (M4)
// ============================================================================
// Request single instance lock to ensure only one instance of the app runs.
// When a second instance is launched (e.g., via protocol URL), we receive
// the 'second-instance' event and can handle the deep link in the existing instance.
// This is required for proper protocol handling on Windows and Linux.

if (!isAutomationMode && !isTestMode) {
  const gotLock = app.requestSingleInstanceLock();

  if (!gotLock) {
    // Another instance is already running; it will handle the deep link.
    // Exit this instance gracefully.
    console.log('[main] Another instance is running, quitting...');
    app.quit();
  } else {
    // We got the lock, so set up the second-instance handler for Windows/Linux deep links.
    // On these platforms, when a second instance is launched with a protocol URL,
    // the existing instance receives this event with the command line arguments.
    app.on('second-instance', (_event, argv) => {
      console.log('[main] Second instance detected, argv:', argv);

      // Find the agent-harbor:// URL in the command line arguments
      const urlArg = argv.find(arg => arg.startsWith(`${PROTOCOL_SCHEME}://`));

      if (urlArg) {
        // Note: handleDeepLink is defined later in the file but will be available
        // at runtime since this callback is only invoked after the app is ready
        handleDeepLink(urlArg);
      }

      // Restore and focus the main window if it exists
      if (mainWindow) {
        if (mainWindow.isMinimized()) {
          mainWindow.restore();
        }
        mainWindow.focus();
      }
    });
  }
} else if (isTestMode) {
  console.log('[main] Skipping single-instance lock in test mode');
}

// ============================================================================
// macOS Deep Link Handler (M4)
// ============================================================================
// On macOS, protocol URLs are delivered via the 'open-url' event.
// This must be registered before app.whenReady() to catch URLs that launch the app.
// Note: handleDeepLink is defined later but will be available at runtime.

if (!isAutomationMode) {
  app.on('open-url', (event, url) => {
    // Prevent default handling
    event.preventDefault();

    console.log(`[main] Received open-url event: ${url}`);

    // Handle the deep link
    // Note: If the app was just launched, the window may not exist yet.
    // handleDeepLink will queue the navigation in that case.
    handleDeepLink(url);
  });
}

// Parse profile path from command line for automation mode
// Format: --profile-path=/path/to/profile
function getProfilePathFromArgs(): string | null {
  const profileArg = process.argv.find(arg => arg.startsWith('--profile-path='));
  if (profileArg) {
    return profileArg.substring('--profile-path='.length);
  }
  return null;
}

function clearStaleDevToolsActivePort(userDataDir: string): void {
  const activePortPath = join(userDataDir, 'DevToolsActivePort');
  try {
    const metadata = lstatSync(activePortPath);
    if (metadata.isFile() || metadata.isSymbolicLink()) {
      rmSync(activePortPath, { force: true });
    }
  } catch {
    // Missing/unreadable means there's nothing to clear before Electron writes
    // its own listener metadata.
  }
}

// Automation mode is a headless child of `ah`, speaking JSON-RPC over stdio.
// Install the parent-link supervision first: an uncaught exception would
// otherwise raise Electron's modal error dialog, which nobody can dismiss and
// which keeps the process alive after its parent is gone. The crash log lands
// in the automation profile's userData once that path is resolved below.
let automationStdio: AutomationStdioLink | null = null;
let automationCrashLogPath: string | null = null;
let automationEarlyExitUnsubscribe: (() => void) | null = null;
if (isAutomationMode) {
  const stdio = new AutomationStdioLink();
  automationStdio = stdio;
  installAutomationCrashHandlers({
    link: stdio,
    exit: code => app.exit(code),
    logFilePath: () => automationCrashLogPath,
  });
  // Until the RPC server subscribes (after app.whenReady), losing the parent
  // simply ends the process.
  automationEarlyExitUnsubscribe = stdio.onParentGone(() => app.exit(0));
  stdio.attach();
}

// In automation mode, set userData from --profile-path early (before app.whenReady)
// so that Chromium's DevToolsActivePort file is created in the profile directory.
// This is needed for CDP self-connection via --remote-debugging-port=0.
if (isAutomationMode) {
  app.commandLine.appendSwitch('remote-debugging-port', '0');
  app.commandLine.appendSwitch('remote-debugging-address', '127.0.0.1');

  // Force the "basic" OSCrypt password store (Linux v10 / hardcoded "peanuts"
  // key) instead of letting Chromium auto-detect gnome-libsecret / kwallet.
  //
  // Agent browser profiles are headless and portable: a profile may be created
  // or logged into by one Chromium instance and driven by another (e.g. an
  // interactive login then `ah ask`). Cookie values are encrypted by OSCrypt,
  // and a libsecret (v11) backend cannot decrypt cookies written by a basic
  // (v10) backend — Chromium silently drops the undecryptable cookies on load,
  // which presents as a logged-out session. Auto-detection is also unstable on
  // headless hosts (a dbus session may be present without a usable keyring).
  // Pinning every automation Chromium to `basic` makes cookie stores decrypt
  // consistently across instances. See the Agent Browser Profiles spec
  // (“Cookie encryption / password store”). Must be set before app.whenReady().
  if (process.platform === 'linux') {
    app.commandLine.appendSwitch('password-store', 'basic');
  }

  // Anti-bot evasion for automated logins to real sites (e.g. chatgpt.com).
  // Two tells must be removed or the site's edge returns 403 to every
  // `/backend-api/*` request (the UI renders but no conversation can start):
  //   1. `navigator.webdriver === true` — set because the window is driven over
  //      CDP. `--disable-blink-features=AutomationControlled` removes it (a JS
  //      override is shadowed by the non-configurable prototype property).
  //   2. A User-Agent containing "Electron"/the app name — also fingerprint-binds
  //      cookies like Cloudflare's `cf_clearance`, which were obtained by the
  //      Chromium that performed the login. Present a plain Chrome UA instead.
  app.commandLine.appendSwitch('disable-blink-features', 'AutomationControlled');
  const chromeMajor = process.versions.chrome?.split('.')[0] ?? '131';
  const uaPlatform =
    process.platform === 'darwin'
      ? 'Macintosh; Intel Mac OS X 10_15_7'
      : process.platform === 'win32'
        ? 'Windows NT 10.0; Win64; x64'
        : 'X11; Linux x86_64';
  app.userAgentFallback =
    `Mozilla/5.0 (${uaPlatform}) AppleWebKit/537.36 (KHTML, like Gecko) ` +
    `Chrome/${chromeMajor}.0.0.0 Safari/537.36`;

  const profilePath = getProfilePathFromArgs();
  if (profilePath) {
    const userDataDir = resolveManagedAutomationUserDataDir(profilePath);
    app.setPath('userData', userDataDir);
    automationCrashLogPath = join(userDataDir, 'automation-main-errors.log');
    clearStaleDevToolsActivePort(userDataDir);
  }
}

// Set userData path early if AH_HOME is set (for tests)
// This ensures electron-store uses the test directory instead of the user's home directory
if (!isAutomationMode && process.env.AH_HOME) {
  const ahHome = process.env.AH_HOME;
  const userDataPath = join(ahHome, '.config', 'agent-harbor-gui');
  app.setPath('userData', userDataPath);
  console.log('[main] Using userData path from AH_HOME:', userDataPath);
}

// Initialize electron-store for persistent configuration (skip in automation mode)
let store: Store | null = null;
if (!isAutomationMode) {
  store = new Store();
}

// Keep a global reference of the window object
let mainWindow: BrowserWindow | null = null;
// The tray icon, its activity feed and the tray channel's feedback
// announcements belong to the resident Tier-1 launcher (`ah-background`), which
// this app starts (see `ensureBackgroundProcessRunning`); a second tray here would put
// two Agent Harbor icons in the menu bar.
// Feedback requests from tasks the launcher submitted come back to the
// launcher, and this app is the surface that serves them in full
// (specs/Communication-Channels.md § "Launcher Channel"): a new one raises a
// notification that opens the request in the app window.
const launcherFeedbackFeed = !isAutomationMode
  ? createTrayFeedbackFeed(
      (_entries, change) => {
        for (const entry of change.announced) {
          showNotification({
            ...feedbackNotification(entry),
            onClick: () => openFeedbackInApp(entry.link),
          });
        }
      },
      { channel: LAUNCHER_CHANNEL, toEntries: appFeedbackEntries },
    )
  : null;

// Application constants
const APP_NAME = 'Agent Harbor';
const WINDOW_WIDTH = 1200;
const WINDOW_HEIGHT = 800;

// Window state management
interface WindowState {
  width: number;
  height: number;
  x?: number;
  y?: number;
  isMaximized: boolean;
}

function saveWindowState(window: BrowserWindow): void {
  if (!store) return; // Skip in automation mode

  const bounds = window.getBounds();
  const isMaximized = window.isMaximized();

  const state: WindowState = {
    width: bounds.width,
    height: bounds.height,
    x: bounds.x,
    y: bounds.y,
    isMaximized,
  };

  store.set('windowState', state);
}

function restoreWindowState(): WindowState | null {
  if (!store) return null; // Skip in automation mode
  return store.get('windowState') as WindowState | null;
}

/**
 * The daemon credential the window was last authorized with; the account
 * limits notifications read the daemon's stream with it. Never logged.
 */
let daemonCredential: GuiCredential | null = null;

/**
 * Optional notifications for pinned accounts (AL21,
 * `account-limits-notifications.ts`): the decision follows the account limits
 * stream, which is read only while they are turned on and something is pinned.
 */
const accountLimitsNotifier = new AccountLimitsNotifier();
const accountLimitsFeed = !isAutomationMode
  ? new AccountLimitsEventFeed(
      event => {
        const gui = getGuiConfig();
        const settings = {
          enabled: gui.accountLimitsNotifications,
          pinnedAccounts: gui.pinnedAccounts,
        };
        for (const notification of accountLimitsNotifier.handle(event, settings)) {
          showNotification({
            title: notification.title,
            body: notification.body,
            onClick: () => openAccountLimits(notification.accountId),
          });
        }
      },
      // A reconnected stream's first snapshot is a baseline (AL21, AL41).
      { onOpen: () => accountLimitsNotifier.rebaseline() },
    )
  : null;

/** Start or stop the account limits stream to match the settings and the credential. */
function syncAccountLimitsNotifications(): void {
  if (!accountLimitsFeed) return;
  const gui = getGuiConfig();
  if (daemonCredential && gui.accountLimitsNotifications && gui.pinnedAccounts.length > 0) {
    accountLimitsFeed.start(daemonCredential);
  } else if (accountLimitsFeed.isRunning()) {
    accountLimitsFeed.stop();
    accountLimitsNotifier.reset();
  }
}

/**
 * Test seam for the Electron integration tests: with `WEBUI_URL` (a mock
 * server) the window normally gets no daemon credential. With
 * `AH_GUI_TOKEN_WITH_WEBUI_URL=1`, in an unpackaged build only, it is obtained
 * as in production (`ah webui --gui-token`, through `AH_BINARY`) before the
 * first page load, so a test can see which requests carry it.
 */
const GUI_TOKEN_WITH_WEBUI_URL = guiTokenWithWebuiUrlEnabled(process.env, app.isPackaged);

/** The in-flight GUI-token request, shared by concurrent callers. */
let daemonAuthorizationInFlight: Promise<void> | null = null;

/**
 * SDS5: obtain the GUI's daemon credential over IPC (`ah webui --gui-token`)
 * and attach it to the main window's requests to the daemon's data endpoints
 * (see `daemon-ui-token.ts`). Concurrent callers share one request. A failure
 * leaves history unavailable in the window and is reported without the token.
 */
function authorizeMainWindowForDaemon(): Promise<void> {
  if (daemonAuthorizationInFlight) {
    return daemonAuthorizationInFlight;
  }
  daemonAuthorizationInFlight = (async () => {
    try {
      const credential = await obtainGuiCredential(getAhBinaryPath());
      const window = mainWindow;
      if (window && !window.isDestroyed()) {
        installDaemonAuthorization(
          window.webContents.session.webRequest,
          credential,
          window.webContents.id,
        );
      }
      daemonCredential = credential;
      syncAccountLimitsNotifications();
    } catch (error) {
      console.warn(
        '[main] Could not obtain the daemon GUI token; history stays unavailable:',
        error instanceof Error ? error.message : String(error),
      );
    } finally {
      daemonAuthorizationInFlight = null;
    }
  })();
  return daemonAuthorizationInFlight;
}

function createMainWindow(): void {
  // Restore previous window state
  const windowState = restoreWindowState();

  // Create the browser window
  mainWindow = new BrowserWindow({
    width: windowState?.width || WINDOW_WIDTH,
    height: windowState?.height || WINDOW_HEIGHT,
    x: windowState?.x,
    y: windowState?.y,
    title: APP_NAME,
    titleBarStyle: process.platform === 'darwin' ? 'hiddenInset' : 'default',
    webPreferences: {
      nodeIntegration: false,
      contextIsolation: true,
      preload: join(__dirname, 'renderer/preload.mjs'),
    },
    show: false, // Don't show until ready-to-show
  });

  // SDS27 (Display is disclosure): the main window shows history transcripts,
  // which can contain revealed secrets once a step-up lifts masking, so mark it
  // as protected from screen capture. In Electron this maps to
  // SetWindowDisplayAffinity(WDA_EXCLUDEFROMCAPTURE) on Windows and
  // NSWindowSharingNone on macOS, so one call-site covers both platforms named
  // in the milestone. It is cheap friction against casual screen scrapers, not
  // protection against a camera or a process reading the window's memory
  // (`specs/Sensitive-Data-Sources.md` § "Display is disclosure"). It is a
  // no-op on Linux/X11, where no such gate exists.
  mainWindow.setContentProtection(true);

  // Links the WebUI opens in a new window (transcript citations, "Open in
  // provider") go to the system browser. This replaces the deny-all handler
  // the `web-contents-created` hook installed, for this window only.
  routeWindowOpensToBrowser(mainWindow.webContents, url => shell.openExternal(url));

  // Restore maximized state
  if (windowState?.isMaximized) {
    mainWindow.maximize();
  }

  // Load the WebUI
  // Priority: WEBUI_URL env var > ah webui subprocess (if autoStart enabled) > waiting page
  const loadWebUI = async () => {
    let webuiUrl: string | null = null;

    if (process.env.WEBUI_URL) {
      // Development override: use provided URL (e.g., mock server)
      webuiUrl = process.env.WEBUI_URL;
      console.log(`[main] Using WEBUI_URL override: ${webuiUrl}`);
      if (GUI_TOKEN_WITH_WEBUI_URL) {
        await authorizeMainWindowForDaemon();
      }
    } else {
      // Check if autoStart is enabled in config
      const autoStart = getWebuiConfigValue('autoStart');

      if (!autoStart) {
        // AutoStart disabled - show waiting page with manual start option
        console.log('[main] WebUI autoStart is disabled, showing waiting page');
        if (mainWindow) {
          mainWindow.loadURL(`data:text/html,
            <html>
              <head><title>${APP_NAME}</title></head>
              <body style="font-family: system-ui; padding: 40px; text-align: center;">
                <h1>${APP_NAME}</h1>
                <p>WebUI auto-start is disabled.</p>
                <p>Use the menu or IPC to start the WebUI manually.</p>
                <p style="margin-top: 20px; color: #666;">
                  <em>To enable auto-start, set <code>webui.autoStart: true</code> in config.</em>
                </p>
              </body>
            </html>
          `);
        }
        return;
      }

      // Production: start ah webui subprocess
      try {
        console.log('[main] Starting ah webui subprocess...');
        webuiUrl = await startAhWebui();
        console.log(`[main] WebUI ready at: ${webuiUrl}`);
        // SDS5: the window gets its daemon credential before the first
        // page load, so the history sidebar is signed in from the start.
        await authorizeMainWindowForDaemon();
      } catch (error) {
        console.error('[main] Failed to start ah webui:', error);
        // Show error page
        if (mainWindow) {
          mainWindow.loadURL(`data:text/html,
            <html>
              <head><title>${APP_NAME} - Error</title></head>
              <body style="font-family: system-ui; padding: 40px; text-align: center;">
                <h1>${APP_NAME}</h1>
                <p style="color: red;">Failed to start the WebUI server</p>
                <p><em>The bundled 'ah' binary could not be started.</em></p>
                <pre style="text-align: left; background: #f5f5f5; padding: 10px; max-width: 600px; margin: 20px auto; overflow-x: auto;">${error}</pre>
                <p style="margin-top: 20px;">
                  <strong>Troubleshooting:</strong><br>
                  - Ensure the app is properly installed<br>
                  - Check Console.app for detailed error logs<br>
                  - Try running 'ah webui' from Terminal
                </p>
              </body>
            </html>
          `);
        }
        return;
      }
    }

    // Load the WebUI URL
    if (webuiUrl) {
      launcherFeedbackFeed?.start(webuiUrl);
      mainWindow
        ?.loadURL(webuiUrl)
        .then(() => {
          // WebUI loaded successfully, process any pending deep links
          processPendingDeepLink();
        })
        .catch(err => {
          console.error('Failed to load WebUI:', err);
          if (mainWindow) {
            mainWindow.loadURL(`data:text/html,
            <html>
              <head><title>${APP_NAME} - Error</title></head>
              <body style="font-family: system-ui; padding: 40px; text-align: center;">
                <h1>${APP_NAME}</h1>
                <p style="color: red;">Failed to load WebUI from ${webuiUrl}</p>
                <p><em>The server started but the page could not be loaded.</em></p>
                <pre style="text-align: left; background: #f5f5f5; padding: 10px;">${err}</pre>
              </body>
            </html>
          `);
          }
        });
    }
  };

  loadWebUI();

  // Show window when ready to prevent visual flash
  mainWindow.once('ready-to-show', () => {
    if (mainWindow) {
      mainWindow.show();
    }
  });

  // Handle window state changes
  mainWindow.on('resize', () => {
    if (mainWindow && !mainWindow.isMaximized()) {
      saveWindowState(mainWindow);
    }
  });

  mainWindow.on('move', () => {
    if (mainWindow && !mainWindow.isMaximized()) {
      saveWindowState(mainWindow);
    }
  });

  mainWindow.on('maximize', () => {
    if (mainWindow) {
      saveWindowState(mainWindow);
    }
  });

  mainWindow.on('unmaximize', () => {
    if (mainWindow) {
      saveWindowState(mainWindow);
    }
  });

  // Handle window closed
  mainWindow.on('closed', () => {
    mainWindow = null;
  });

  // Forward renderer console messages to both stdout and a log file so that
  // client-side errors are visible even when DevTools is not open and the app
  // is launched via `open` (where stdout is discarded).
  const rendererLogDir = join(app.getPath('userData'), 'logs');
  mkdirSync(rendererLogDir, { recursive: true });
  const rendererLogPath = join(rendererLogDir, 'renderer.log');
  mainWindow.webContents.on('console-message', (_event, level, message, line, sourceId) => {
    const tag = ['[verbose]', '[info]', '[warn]', '[error]'][level] ?? `[level=${level}]`;
    const entry = `${new Date().toISOString()} ${tag} ${message} (${sourceId}:${line})\n`;
    console.log(`[webui-renderer] ${tag} ${message} (${sourceId}:${line})`);
    try {
      appendFileSync(rendererLogPath, entry);
    } catch {
      /* best effort */
    }
  });

  // Open DevTools in development
  if (process.env.NODE_ENV === 'development') {
    mainWindow.webContents.openDevTools();
  }
}

// ============================================================================
// Deep Link Handling (M4)
// ============================================================================

/**
 * Pending deep link URL that was received before the window was ready.
 * This can happen when the app is launched via a protocol URL.
 */
let pendingDeepLinkUrl: string | null = null;

/**
 * Navigate the main window to a specific WebUI route.
 *
 * This function constructs the full URL by combining the current WebUI base URL
 * with the route path. If the window is not ready yet, the navigation is deferred.
 *
 * @param route - The route path to navigate to (e.g., '/tasks/abc123')
 */
function navigateToRoute(route: string): void {
  if (!mainWindow) {
    console.log(`[main] Window not ready, cannot navigate to route: ${route}`);
    return;
  }

  // Get the current URL of the window to determine the WebUI base URL
  const currentUrl = mainWindow.webContents.getURL();

  let baseUrl: string;

  if (process.env.WEBUI_URL) {
    // Development override
    baseUrl = process.env.WEBUI_URL.replace(/\/$/, '');
  } else if (currentUrl && currentUrl.startsWith('http')) {
    // Extract base URL from current page (e.g., http://127.0.0.1:8080/some/page -> http://127.0.0.1:8080)
    try {
      const url = new URL(currentUrl);
      baseUrl = `${url.protocol}//${url.host}`;
    } catch {
      console.error('[main] Failed to parse current URL:', currentUrl);
      return;
    }
  } else {
    // Fallback: WebUI might not be loaded yet, use default
    console.log('[main] WebUI not loaded yet, deferring navigation');
    // Store as pending and navigate when window is ready
    pendingDeepLinkUrl = route;
    return;
  }

  const fullUrl = `${baseUrl}${route}`;
  console.log(`[main] Navigating to: ${fullUrl}`);

  mainWindow.loadURL(fullUrl).catch(err => {
    console.error('[main] Failed to navigate to route:', err);
  });
}

/**
 * Show the main window on the account limits dashboard (the application
 * menu's "Account limits", `agent-harbor://account-limits` from the Tier-1
 * tray, and a click on an account limits notification, which marks that
 * account: `#<account_id>`, percent-encoded, as the Credentials page links it).
 */
function openAccountLimits(accountId?: string): void {
  if (!mainWindow) createMainWindow();
  if (mainWindow) {
    if (mainWindow.isMinimized()) mainWindow.restore();
    mainWindow.show();
    mainWindow.focus();
  }
  const fragment = accountId ? `#${encodeURIComponent(accountId)}` : '';
  navigateToRoute(`${ACCOUNT_LIMITS_ROUTE}${fragment}`);
}

/**
 * Open a feedback request in the app window.
 *
 * `link` is the request's link as the daemon minted it (on its public
 * origin, `/tasks/<task>?feedback=<id>`); the same route is opened in this
 * app's window, whose WebUI serves the request in full. Used by feedback
 * notifications.
 */
function openFeedbackInApp(link: string): void {
  let route: string;
  try {
    const url = new URL(link);
    route = `${url.pathname}${url.search}`;
  } catch {
    console.error('[main] Ignoring malformed feedback link:', link);
    return;
  }
  if (!mainWindow) createMainWindow();
  if (mainWindow) {
    if (mainWindow.isMinimized()) mainWindow.restore();
    mainWindow.show();
    mainWindow.focus();
  }
  navigateToRoute(route);
}

/**
 * Handle an incoming deep link URL.
 *
 * This function parses the agent-harbor:// URL, validates it, and navigates
 * the main window to the appropriate WebUI route.
 *
 * @param url - The full deep link URL (e.g., 'agent-harbor://task/abc123')
 */
function handleDeepLink(url: string): void {
  console.log(`[main] Handling deep link: ${url}`);

  const result = parseAgentHarborUrl(url);

  if (!result.success) {
    console.error(`[main] Invalid deep link URL: ${result.error}`);
    // TODO: Consider showing a notification to the user about the invalid URL
    return;
  }

  const route = getWebuiRoute(result.action);
  console.log(`[main] Parsed deep link -> route: ${route}`);

  // Log TUI flag for future implementation
  if (result.action.type === 'task' && (result.action as TaskUrlAction).launchTui) {
    console.log('[main] TUI launch requested (not yet implemented)');
  }

  // Ensure window exists and is visible
  if (!mainWindow) {
    // Store the route and let it be handled when the window is created
    pendingDeepLinkUrl = route;
    console.log('[main] Window not created yet, storing pending deep link');
    return;
  }

  // Restore and focus the window
  if (mainWindow.isMinimized()) {
    mainWindow.restore();
  }
  mainWindow.show();
  mainWindow.focus();

  // Navigate to the route
  navigateToRoute(route);
}

/**
 * Process any pending deep link that was received before the window was ready.
 * This should be called after the window has loaded its initial content.
 */
function processPendingDeepLink(): void {
  if (pendingDeepLinkUrl) {
    console.log(`[main] Processing pending deep link: ${pendingDeepLinkUrl}`);
    const route = pendingDeepLinkUrl;
    pendingDeepLinkUrl = null;

    // Navigate to the pending route
    navigateToRoute(route);
  }
}

// Test native addon functionality on startup (skip verbose logging in automation mode)
if (!isAutomationMode) {
  console.log('Skipping native addon test (addon removed)');
}

// IPC handlers for renderer process communication
ipcMain.handle('get-app-version', () => {
  return app.getVersion();
});

ipcMain.handle('get-platform', () => {
  return process.platform;
});

ipcMain.handle('test-native-addon', () => {
  // Native addon removed - no longer needed
  return {
    success: true,
    message: 'Native addon removed',
  };
});

ipcMain.handle('minimize-window', () => {
  if (mainWindow) {
    mainWindow.minimize();
  }
});

ipcMain.handle('maximize-window', () => {
  if (mainWindow) {
    if (mainWindow.isMaximized()) {
      mainWindow.unmaximize();
    } else {
      mainWindow.maximize();
    }
  }
});

ipcMain.handle('close-window', () => {
  if (mainWindow) {
    mainWindow.close();
  }
});

// Automation window IPC: show/hide the hidden automation shell used by Playwright
ipcMain.handle('automation-show', async () => {
  await automationShell.ensureWindow({ show: true });
  automationShell.show();
});

ipcMain.handle('automation-hide', () => {
  automationShell.hide();
});

ipcMain.handle(
  'automation-create',
  async (_evt, opts: { width?: number; height?: number; show?: boolean }) => {
    const win = await automationShell.ensureWindow(opts);
    return win.id;
  },
);

ipcMain.handle('automation-load', async (_evt, url: string) => {
  await automationShell.loadTarget(url);
});

ipcMain.handle('automation-id', () => automationShell.id());

// ============================================================================
// WebUI Configuration IPC Handlers (M3)
// ============================================================================

/**
 * Handle renderer request for complete webui configuration.
 * Returns all webui settings with defaults applied.
 */
ipcMain.handle('webui-config-get', () => {
  try {
    return { success: true, config: getWebuiConfig() };
  } catch (error) {
    console.error('[main] Failed to get webui config:', error);
    return {
      success: false,
      error: error instanceof Error ? error.message : String(error),
    };
  }
});

/**
 * Handle renderer request to get a single webui config value.
 * @param key - The config key to retrieve
 */
ipcMain.handle('webui-config-get-value', (_evt, key: keyof WebuiConfig) => {
  try {
    return { success: true, value: getWebuiConfigValue(key) };
  } catch (error) {
    console.error(`[main] Failed to get webui config value '${key}':`, error);
    return {
      success: false,
      error: error instanceof Error ? error.message : String(error),
    };
  }
});

/**
 * Handle renderer request to set a single webui config value.
 * @param key - The config key to update
 * @param value - The new value
 */
ipcMain.handle(
  'webui-config-set-value',
  <K extends keyof WebuiConfig>(_evt: unknown, key: K, value: WebuiConfig[K]) => {
    try {
      setWebuiConfigValue(key, value);
      console.log(`[main] WebUI config '${key}' set to:`, value);
      return { success: true };
    } catch (error) {
      console.error(`[main] Failed to set webui config value '${key}':`, error);
      return {
        success: false,
        error: error instanceof Error ? error.message : String(error),
      };
    }
  },
);

/**
 * Handle renderer request to reset webui config to defaults.
 */
ipcMain.handle('webui-config-reset', () => {
  try {
    resetWebuiConfig();
    console.log('[main] WebUI config reset to defaults');
    return { success: true, config: getWebuiConfig() };
  } catch (error) {
    console.error('[main] Failed to reset webui config:', error);
    return {
      success: false,
      error: error instanceof Error ? error.message : String(error),
    };
  }
});

// ============================================================================
// WebUI Status IPC Handlers (M2)
// ============================================================================

/**
 * Handle renderer request for current webui status.
 * Returns the current status from the subprocess manager.
 */
ipcMain.handle('webui-status-request', () => {
  return getWebuiStatus();
});

/**
 * Handle renderer request to restart the webui subprocess.
 * Returns the new URL on success, or throws on error.
 */
ipcMain.handle('webui-restart', async () => {
  try {
    const url = await requestRestartAhWebui();
    return { success: true, url };
  } catch (error) {
    console.error('[main] WebUI restart failed:', error);
    return {
      success: false,
      error: error instanceof Error ? error.message : String(error),
    };
  }
});

// ============================================================================
// Notification IPC Handlers (M6)
// ============================================================================

/**
 * Set up IPC handlers for native OS notifications.
 * This allows the renderer (WebUI) to trigger notifications for task completion, etc.
 */
setupNotificationIpcHandlers(ipcMain);

/**
 * Subscribe to webui status updates and forward them to all renderer windows.
 * Also shows OS notifications for significant status changes.
 * This is set up once at module load time (skip in automation mode).
 */
let previousWebuiStatus: string | null = null;

if (!isAutomationMode) {
  onStatusUpdate(update => {
    // Forward status updates to all open BrowserWindows
    for (const window of BrowserWindow.getAllWindows()) {
      if (!window.isDestroyed()) {
        window.webContents.send('webui-status-update', update);
      }
    }

    if (update.status === 'ready') {
      const webuiUrl = process.env.WEBUI_URL ?? getWebuiUrl();
      if (!process.env.WEBUI_URL) {
        // SDS5: a (re)started daemon knows none of the tokens it issued
        // before, so the window asks for a new one.
        void authorizeMainWindowForDaemon();
      }
      if (webuiUrl) {
        launcherFeedbackFeed?.start(webuiUrl);
      }
    } else {
      launcherFeedbackFeed?.stop();
    }

    // Show OS notifications for significant status changes (M6)
    // Only notify when transitioning to certain states (not on every update)
    if (update.status !== previousWebuiStatus) {
      switch (update.status) {
        case 'restarting':
          // WebUI crashed and is attempting to restart
          showWebuiCrashNotification(update.restartAttempt, update.maxRestartAttempts);
          break;

        case 'ready':
          // WebUI is back online - only notify if we were previously in error/restarting state
          if (previousWebuiStatus === 'restarting' || previousWebuiStatus === 'error') {
            showWebuiRestartNotification();
          }
          break;

        case 'error':
          // Persistent error (e.g., max restart attempts reached)
          if (update.error) {
            showWebuiErrorNotification(update.error);
          }
          break;
      }

      previousWebuiStatus = update.status;
    }
  });
}

// App event handlers
app.whenReady().then(async () => {
  if (isAutomationMode) {
    // Automation mode: profile path was already set early (before app.whenReady)
    // via getProfilePathFromArgs() — see above. Start RPC server.

    // Start the JSON-RPC server over stdio
    try {
      // The server takes over the parent-gone handling (graceful, bounded
      // shutdown of its browser sessions) from the early-exit fallback.
      automationEarlyExitUnsubscribe?.();
      automationEarlyExitUnsubscribe = null;
      await startAutomationRpcServer({ stdio: automationStdio ?? undefined });
      // Server is now running and listening on stdin
    } catch (error) {
      console.error('[Automation Mode] Failed to start RPC server:', error);
      app.quit();
    }
  } else {
    // Normal mode: create the main window
    createMainWindow();

    // Create application menu
    createApplicationMenu({ openAccountLimits: () => openAccountLimits() });
    // Turning account limits notifications on or off, or pinning an account,
    // through the app takes effect at once.
    onGuiConfigChange(syncAccountLimitsNotifications);
    console.log('[main] Application menu initialized');

    // The tray icon and launcher hotkeys live in the resident Tier-1
    // launcher; make sure it is registered for login and running.
    ensureBackgroundProcessRunning({
      ahBinary: getAhBinaryPath(),
      registerAutostart: app.isPackaged,
      // An AppImage runs from a temporary mount; relaunch it through the
      // image itself. A development build has no executable of its own.
      appBinary: app.isPackaged ? (process.env['APPIMAGE'] ?? process.execPath) : undefined,
    });

    // Initialize global keyboard shortcuts (M7)
    // These work even when the app is not focused
    const shortcutsConfig = getShortcutsConfig();
    const shortcutsResult = registerGlobalShortcuts(
      {
        onToggleWindow: () => {
          console.log('[main] Shortcut: Toggle window');
          if (mainWindow) {
            if (mainWindow.isVisible()) {
              mainWindow.hide();
            } else {
              mainWindow.show();
              mainWindow.focus();
            }
          } else {
            // Window was closed, recreate it
            createMainWindow();
          }
        },
        onRestartWebui: () => {
          console.log('[main] Shortcut: Restart WebUI');
          requestRestartAhWebui().catch(error => {
            console.error('[main] Failed to restart WebUI via shortcut:', error);
          });
        },
      },
      shortcutsConfig,
    );
    if (shortcutsResult.allSuccessful) {
      console.log('[main] Global keyboard shortcuts initialized');
    } else {
      console.warn('[main] Some global shortcuts failed to register:', shortcutsResult.results);
    }

    // Setup onboarding wizard IPC handlers (M30)
    // Import wizard-window dynamically after userData is set
    const wizardModule = await import('./onboarding-wizard/wizard-window');
    wizardModule.setupWizardIpcHandlers();
    console.log('[main] Onboarding wizard IPC handlers initialized');

    // Check if onboarding wizard should be shown on first launch (M30)
    // This replaces the individual prompts for CLI symlink, FSKit, and daemon
    // with a unified guided setup experience.
    wizardModule
      .shouldShowWizardOnLaunch()
      .then(async shouldShow => {
        if (shouldShow) {
          console.log('[main] First launch detected, showing onboarding wizard');
          // Show wizard after a brief delay to let the main window settle
          setTimeout(() => {
            wizardModule.showWizard().catch(error => {
              console.error('[main] Failed to show onboarding wizard:', error);
            });
          }, 500);
        } else {
          console.log('[main] Onboarding already completed, skipping wizard');
        }
      })
      .catch(error => {
        console.error('[main] Failed to check wizard status:', error);
      });

    // Legacy individual prompts (will be removed once wizard is fully integrated)
    // These are now replaced by the unified onboarding wizard above
    if (process.platform === 'darwin') {
      // NOTE: These are commented out as they're now handled by the wizard
      // checkAndPromptForCliSymlink().catch(error => {
      //   console.error('[main] CLI symlink check failed:', error);
      // });
      // checkAndActivateFskitExtension().catch(error => {
      //   console.error('[main] FSKit extension activation failed:', error);
      // });
      // checkAndPromptForDaemonInstall().catch(error => {
      //   console.error('[main] Daemon installation check failed:', error);
      // });
    }

    // Check for deep link URL in command line arguments (Windows/Linux)
    // When the app is launched fresh via a protocol URL, the URL is passed as an argument.
    // On macOS, protocol URLs are handled via the 'open-url' event instead.
    if (process.platform !== 'darwin') {
      const urlArg = process.argv.find(arg => arg.startsWith(`${PROTOCOL_SCHEME}://`));
      if (urlArg) {
        console.log(`[main] Found deep link URL in command line: ${urlArg}`);
        handleDeepLink(urlArg);
      }
    }

    app.on('activate', () => {
      // On macOS it's common to re-create a window in the app when the
      // dock icon is clicked and there are no other windows open
      if (BrowserWindow.getAllWindows().length === 0) {
        createMainWindow();
      }
    });
  }
});

// Quit when all windows are closed, except on macOS
// In automation mode, we stay alive even with no windows (RPC server keeps running)
app.on('window-all-closed', () => {
  if (!isAutomationMode && process.platform !== 'darwin') {
    app.quit();
  }
});

// Clean up resources before quitting
app.on('before-quit', () => {
  console.log('[main] App quitting, cleaning up resources...');
  launcherFeedbackFeed?.stop();
  accountLimitsFeed?.stop();
  // Stop ah webui subprocess
  stopAhWebui();
});

// Also handle will-quit for extra safety
app.on('will-quit', () => {
  // Unregister global shortcuts to avoid orphaned shortcut registrations
  unregisterGlobalShortcuts();
  launcherFeedbackFeed?.stop();
  stopAhWebui();
});

// Security: Prevent new window creation
app.on('web-contents-created', (_event, contents) => {
  contents.setWindowOpenHandler(() => {
    // Prevent new window creation
    return { action: 'deny' };
  });
});
