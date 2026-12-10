/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { app, BrowserWindow, clipboard, dialog, ipcMain, powerMonitor, shell } from 'electron';
import { type OsAttention, startOsAttention } from './attention';
import { join, dirname, resolve } from 'path';
import { appendFileSync, lstatSync, mkdirSync, rmSync } from 'fs';
import { fileURLToPath } from 'url';
import Store from 'electron-store';
import { automationShell } from './browser-automation/automation-shell';
import { automationSideChannelSwitches } from './browser-automation/side-channels';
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
import { startBackgroundProcess } from './background-process';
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
import { execFile } from 'node:child_process';
import { deliverToDashboard, deliveryNotice, type AhRunner } from './tui-delivery';
import { decideIntent, parseIntent } from './intent-resolver';
import {
  deliverSessionIntent,
  isSessionIntent,
  readSessionPopupPolicy,
  fallbackRoute,
  type SessionIntent,
} from './session-intent';
import { OsConfirmationGate, askOsConfirmation, type DialogAnswer } from './session-intent-confirm';
import {
  parseAgentHarborUrl,
  getWebuiRoute,
  isPortalLink,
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
// NOTE: wizard-window is imported dynamically after userData is set (see below)
import { createApplicationMenu, type ApplicationMenuActions } from './menu';
import { startWindowsUpdater, type WindowsUpdater } from './windows-updater';
import { readSourceRevision } from './app-version';
import { openHealthWindow, setupHealthIpcHandlers } from './health/health-window';
import { readWebuiMotion } from './ui-motion';
import { routeWindowOpensToBrowser } from './external-links';
import { showWhenFirstReady } from './window-show';
import {
  DEFAULT_TITLE_BAR_COLORS,
  overlayTakesColors,
  parseTitleBarColors,
  resolveWindowFrame,
  TITLE_BAR_COLORS_CHANNEL,
  windowChromeOptions,
  type TitleBarColors,
  type WindowFrame,
} from './window-controls';
import { InboxNotifier, inboxItemRoute, inboxNotification } from './inbox-notifications';
import {
  EDITORS,
  EditorLinkDispatcher,
  openSessionInEditor,
  type EditorId,
  type EditorLaunchDeps,
} from './open-in-editor';
import {
  escapeHtml,
  htmlDataUrl,
  LOADING_PAGE_BACKGROUND,
  loadingPageUrl,
  loadingStatusScript,
} from './loading-page';
import {
  guiTokenWithWebuiUrlEnabled,
  installDaemonAuthorization,
  obtainGuiCredential,
  type GuiCredential,
} from './daemon-ui-token';
import { AccountLimitsEventFeed, AccountLimitsNotifier } from './account-limits-notifications';
import { DeepLinkNavigator, findDeepLinkInArgv } from './deep-link-navigation';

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

// The listener is registered in test mode too, where no lock is taken (two
// test apps must not collide) and the event therefore never fires on its own:
// the Electron tests emit it to deliver a link the way a second instance does
// (`tests/account-limits.spec.ts`, AL46).

if (!isAutomationMode && !isTestMode) {
  const gotLock = app.requestSingleInstanceLock();

  if (!gotLock) {
    // Another instance is running; it handles the deep link.
    console.log('[main] Another instance is running, quitting...');
    app.quit();
  }
} else if (isTestMode) {
  console.log('[main] Skipping single-instance lock in test mode');
}

if (!isAutomationMode) {
  // On Windows and Linux, a link opened while the app runs starts a second
  // instance, which quits above; this instance receives its command line.
  app.on('second-instance', (_event, argv) => {
    console.log('[main] Second instance detected, argv:', argv);

    const urlArg = findDeepLinkInArgv(argv);
    if (urlArg) {
      handleDeepLink(urlArg);
    }

    // The app comes forward whatever the link said (a refused link leaves
    // the window on its view).
    if (mainWindow) {
      if (mainWindow.isMinimized()) {
        mainWindow.restore();
      }
      mainWindow.focus();
    }
  });
}

// ============================================================================
// macOS Deep Link Handler (M4)
// ============================================================================
// On macOS, protocol URLs are delivered via the 'open-url' event.
// This must be registered before app.whenReady() to catch URLs that launch the app.

if (!isAutomationMode) {
  app.on('open-url', (event, url) => {
    event.preventDefault();
    console.log(`[main] Received open-url event: ${url}`);
    // Before `ready` (a launch by the link) the route waits for the window
    // (`deep-link-navigation.ts`).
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
  // No page of an agent-driven window resolves a name without a request
  // (DNS prefetch); see browser-automation/side-channels.ts.
  for (const [name, value] of automationSideChannelSwitches()) {
    app.commandLine.appendSwitch(name, value);
  }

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

/** The installed Windows app's updater; `null` elsewhere (windows-updater.ts). */
let windowsUpdater: WindowsUpdater | null = null;

/** The electron-store key of the last update result shown (its `finishedAt`). */
const LAST_UPDATE_RESULT_KEY = 'windowsUpdater.lastResultShown';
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

// DAPP-AREQ3: one OS notification per inbox item that waits for the
// operator (a question, a permission gate, a login request), local or relayed
// from a connected hub; clicking it opens the item's session in this window.
const inboxNotifier = !isAutomationMode
  ? new InboxNotifier(item =>
      showNotification({
        ...inboxNotification(item),
        onClick: () => navigateToRoute(inboxItemRoute(item)),
      }),
    )
  : null;

// Application constants
const APP_NAME = 'Agent Harbor';
const WINDOW_WIDTH = 1200;
const WINDOW_HEIGHT = 800;

/** The channel telling the WebUI the window entered or left full screen (no window controls there). */
const WINDOW_FULL_SCREEN_CHANNEL = 'window:full-screen';

/** Log tags for the `level` of a WebContents `console-message` event. */
const CONSOLE_MESSAGE_TAGS: Readonly<Record<string, string>> = {
  debug: '[verbose]',
  info: '[info]',
  warning: '[warn]',
  error: '[error]',
};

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

/** The main window's frame, decided when it is created (window-controls.ts). */
let windowFrame: WindowFrame = 'overlay';

/**
 * The overlay's colours: the WebUI's theme bar colours once it reports them
 * (kept across a re-created window), the loading page's before.
 */
let titleBarColors: TitleBarColors = DEFAULT_TITLE_BAR_COLORS;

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
  windowFrame = resolveWindowFrame(
    process.platform,
    isAutomationMode ? 'auto' : getGuiConfig().windowFrame,
    process.env,
  );

  // Create the browser window
  mainWindow = new BrowserWindow({
    width: windowState?.width || WINDOW_WIDTH,
    height: windowState?.height || WINDOW_HEIGHT,
    x: windowState?.x,
    y: windowState?.y,
    title: APP_NAME,
    // No title bar on any OS: the WebUI draws the whole window and the OS
    // window controls are drawn over its top bar (the Window Controls
    // Overlay; the WebUI reserves their room from its geometry), unless the
    // `gui.windowFrame` setting or a Linux tiling WM keeps the native frame
    // (window-controls.ts, Agent-Harbor-GUI.md § Window Management).
    ...windowChromeOptions(process.platform, windowFrame, titleBarColors),
    // The WebUI's page colour, so no frame is ever painted in another
    // colour between the loading page and the WebUI (DAPP-AREQ2).
    backgroundColor: LOADING_PAGE_BACKGROUND,
    webPreferences: {
      nodeIntegration: false,
      contextIsolation: true,
      preload: join(__dirname, 'renderer/preload.mjs'),
    },
    show: false, // Shown on the loading page's first paint (showWhenFirstReady below)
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

  // DAPP-AREQ2: the branded loading page goes in at once, so the window is
  // shown on its first paint instead of after `ah webui` is ready. Electron
  // keeps it on screen until the WebUI's first page replaces it.
  const shownWindow = mainWindow;
  // Every later load waits for this one: a load started before it commits
  // cancels it, and the window would then show empty until the WebUI paints
  // (the `WEBUI_URL` path loads the WebUI without awaiting anything first).
  const loadingPageShown = shownWindow.loadURL(loadingPageUrl(APP_NAME)).catch(() => {
    // A window closed while loading: nothing to wait for.
  });
  /** Set the loading page's status line; on any other page it does nothing. */
  const setLoadingStatus = (status: string) => {
    if (!shownWindow.isDestroyed()) {
      shownWindow.webContents.executeJavaScript(loadingStatusScript(status)).catch(() => undefined);
    }
  };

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
        await loadingPageShown;
        if (mainWindow) {
          mainWindow.loadURL(
            htmlDataUrl(`
            <html>
              <head><title>${APP_NAME}</title></head>
              <body style="font-family: system-ui; padding: 40px; text-align: center; background: ${LOADING_PAGE_BACKGROUND}; color: #e5e7eb;">
                <h1>${APP_NAME}</h1>
                <p>WebUI auto-start is disabled.</p>
                <p>Use the menu or IPC to start the WebUI manually.</p>
                <p style="margin-top: 20px; color: #9aa4b8;">
                  <em>To enable auto-start, set <code>webui.autoStart: true</code> in config.</em>
                </p>
              </body>
            </html>
          `),
          );
        }
        return;
      }

      // Production: start ah webui subprocess
      try {
        console.log('[main] Starting ah webui subprocess...');
        webuiUrl = await startAhWebui();
        console.log(`[main] WebUI ready at: ${webuiUrl}`);
        setLoadingStatus('Connecting…');
        // SDS5: the window gets its daemon credential before the first
        // page load, so the history sidebar is signed in from the start.
        await authorizeMainWindowForDaemon();
      } catch (error) {
        console.error('[main] Failed to start ah webui:', error);
        // Show error page
        await loadingPageShown;
        if (mainWindow) {
          mainWindow.loadURL(
            htmlDataUrl(`
            <html>
              <head><title>${APP_NAME} - Error</title></head>
              <body style="font-family: system-ui; padding: 40px; text-align: center; background: ${LOADING_PAGE_BACKGROUND}; color: #e5e7eb;">
                <h1>${APP_NAME}</h1>
                <p style="color: #ff716c;">Failed to start the WebUI server</p>
                <p><em>The bundled 'ah' binary could not be started.</em></p>
                <pre style="text-align: left; background: #111a2e; color: #e5e7eb; padding: 10px; max-width: 600px; margin: 20px auto; overflow-x: auto;">${escapeHtml(String(error))}</pre>
                <p style="margin-top: 20px;">
                  <strong>Troubleshooting:</strong><br>
                  - Ensure the app is properly installed<br>
                  - Check Console.app for detailed error logs<br>
                  - Try running 'ah webui' from Terminal
                </p>
              </body>
            </html>
          `),
          );
        }
        return;
      }
    }

    // Load the WebUI URL
    await loadingPageShown;
    if (webuiUrl) {
      setLoadingStatus('Loading…');
      launcherFeedbackFeed?.start(webuiUrl);
      inboxNotifier?.start(webuiUrl);
      editorLinks.webuiReady(webuiUrl);
      mainWindow
        ?.loadURL(webuiUrl)
        .then(() => {
          // The WebUI's first page loaded: a deep link that waited for it
          // loads now, on this origin.
          if (webuiUrl) deepLinks.webuiLoaded(webuiUrl);
        })
        .catch(err => {
          console.error('Failed to load WebUI:', err);
          if (mainWindow) {
            mainWindow.loadURL(
              htmlDataUrl(`
            <html>
              <head><title>${APP_NAME} - Error</title></head>
              <body style="font-family: system-ui; padding: 40px; text-align: center; background: ${LOADING_PAGE_BACKGROUND}; color: #e5e7eb;">
                <h1>${APP_NAME}</h1>
                <p style="color: #ff716c;">Failed to load WebUI from ${escapeHtml(webuiUrl)}</p>
                <p><em>The server started but the page could not be loaded.</em></p>
                <pre style="text-align: left; background: #111a2e; color: #e5e7eb; padding: 10px;">${escapeHtml(String(err))}</pre>
              </body>
            </html>
          `),
            );
          }
        });
    }
  };

  loadWebUI();

  // Show the window when it is ready (no visual flash) or, where the hidden
  // window never paints (Wayland), when its first load ends.
  showWhenFirstReady(mainWindow);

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

  // In full screen every OS hides the window controls, so the WebUI drops its
  // window-controls safe area (src/lib/window-controls.ts in the WebUI). The
  // overlay's own geometry follows too, but late on Linux (Electron 41).
  if (windowFrame === 'overlay') {
    const sendFullScreen = () => {
      if (mainWindow) {
        mainWindow.webContents.send(WINDOW_FULL_SCREEN_CHANNEL, mainWindow.isFullScreen());
      }
    };
    mainWindow.on('enter-full-screen', sendFullScreen);
    mainWindow.on('leave-full-screen', sendFullScreen);
    mainWindow.webContents.on('did-finish-load', sendFullScreen);
  }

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
    deepLinks.windowClosed();
  });

  // Forward renderer console messages to both stdout and a log file so that
  // client-side errors are visible even when DevTools is not open and the app
  // is launched via `open` (where stdout is discarded).
  const rendererLogDir = join(app.getPath('userData'), 'logs');
  mkdirSync(rendererLogDir, { recursive: true });
  const rendererLogPath = join(rendererLogDir, 'renderer.log');
  // The details are read from the event object: Electron 35 deprecated the
  // positional `level, message, line, sourceId` arguments (removed in 47) and
  // made `level` a string ('debug' | 'info' | 'warning' | 'error').
  // https://www.electronjs.org/docs/latest/breaking-changes#deprecated-level-message-line-and-sourceid-arguments-in-console-message-event-on-webcontents
  mainWindow.webContents.on('console-message', event => {
    const { level, message, lineNumber: line, sourceId } = event;
    const tag = CONSOLE_MESSAGE_TAGS[level] ?? `[level=${level}]`;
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
 * Delivers deep links and the app's own "open this page" requests to the main
 * window (`deep-link-navigation.ts`): a route that arrives before the app is
 * ready, before the window exists or before its first WebUI page has loaded
 * waits for that page instead of being overwritten by it (AL46).
 */
const deepLinks = new DeepLinkNavigator({
  isAppReady: () => app.isReady(),
  hasWindow: () => mainWindow !== null,
  createWindow: () => createMainWindow(),
  revealWindow: () => {
    if (!mainWindow) return;
    if (mainWindow.isMinimized()) mainWindow.restore();
    mainWindow.show();
    mainWindow.focus();
  },
  loadUrl: url => {
    console.log(`[main] Navigating to: ${url}`);
    mainWindow?.loadURL(url).catch(err => {
      console.error('[main] Failed to navigate to route:', err);
    });
  },
});

/** Show the main window on a WebUI route (e.g. '/tasks/abc123'), see {@link deepLinks}. */
function navigateToRoute(route: string): void {
  const outcome = deepLinks.openRoute(route);
  if (outcome.kind === 'queued') {
    console.log(`[main] WebUI not loaded yet, route waits for it: ${outcome.route}`);
  } else if (outcome.kind === 'refused') {
    console.error(`[main] Not navigating: ${outcome.error}`);
  }
}

/**
 * Show the main window on the account limits dashboard (the application
 * menu's "Account limits", `agent-harbor://account-limits` from the Tier-1
 * tray, and a click on an account limits notification, which marks that
 * account: `#<account_id>`, percent-encoded, as the Credentials page links it).
 */
function openAccountLimits(accountId?: string): void {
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

  // A session popup or an account switch (M9e) is parsed by the intent
  // resolver: the URL parser below does not know the session forms.
  const parsedIntent = parseIntent(url);
  if (parsedIntent.ok && isSessionIntent(parsedIntent.intent)) {
    void handleSessionLink(parsedIntent.intent);
    return;
  }

  // A link that asks for the TUI goes to the user's primary dashboard when one
  // runs (AUL-AREQ2). The parser is first asked as if a dashboard were
  // available; `ah tui open` then finds out whether one is, and when none is
  // (or the dashboard cannot show the target) the link opens in the app with a
  // notice, as below.
  const asTui = parseAgentHarborUrl(url, { tuiAvailable: true });
  if (asTui.success && asTui.surface === 'tui') {
    void deliverToDashboard(asTui.action, runAh).then(delivery => {
      if (delivery?.kind === 'delivered') {
        console.log(`[main] Deep link delivered to the dashboard ${delivery.beacon}`);
        showLinkNotice(deliveryNotice(delivery));
        return;
      }
      if (delivery !== null) {
        console.log(`[main] Deep link not delivered to a dashboard (${delivery.kind})`);
        showLinkNotice(deliveryNotice(delivery));
        openLinkInApp(url, { noticeShown: true });
        return;
      }
      openLinkInApp(url, { noticeShown: false });
    });
    return;
  }
  openLinkInApp(url, { noticeShown: false });
}

/** The confirmations from OS links: at most one open (`session-intent-confirm.ts`). */
const osConfirmations = new OsConfirmationGate();

/**
 * Runs a session popup or an account switch from an OS link (M9e,
 * `specs/Intents.md` § "Open a session popup"): decided by the link policy,
 * confirmed when it asks, delivered to the session's live viewers, and when no
 * viewer takes it, the task page opens with the popup.
 */
async function handleSessionLink(intent: SessionIntent): Promise<void> {
  const policy = await readSessionPopupPolicy(runAh);
  const decision = decideIntent(intent, 'os', false, { sessionPopup: policy });
  if (decision.decision === 'refuse') {
    console.log(`[main] Session link refused: ${decision.reason}`);
    return;
  }
  if (decision.decision === 'ask') {
    const outcome = await askOsConfirmation(osConfirmations, Date.now, signal =>
      confirmSessionIntent(intent, signal),
    );
    if (outcome !== 'confirmed') {
      console.log(`[main] Session link not run (${outcome})`);
      return;
    }
  }
  const delivery = await deliverSessionIntent(intent, runAh);
  const route = fallbackRoute(intent, delivery);
  if (route === null) {
    console.log(`[main] Session link delivered to a live viewer of ${intent.session}`);
    return;
  }
  console.log(
    `[main] Session link not taken by a viewer (${delivery.kind}); opening the task page`,
  );
  navigateToRoute(route);
}

/**
 * The confirmation of a session intent from an OS link: a native dialog that
 * names the action from the validated parts only, with Cancel as the default.
 * Its answer is classified by the timing rules in `session-intent-confirm.ts`.
 */
async function confirmSessionIntent(
  intent: SessionIntent,
  signal: AbortSignal,
): Promise<DialogAnswer> {
  const action =
    intent.form === 'account.switch'
      ? `Switch the account of session ${intent.session}${intent.to === undefined ? '' : ` to ${intent.to}`}?`
      : `Open the ${intent.popup} popup for session ${intent.session}?`;
  const options = {
    type: 'question' as const,
    message: action,
    detail:
      'A link from a browser or another app asked for this. Nothing changes until you confirm.',
    buttons: ['Cancel', 'Confirm'],
    defaultId: 0,
    cancelId: 0,
    signal,
  };
  const result = mainWindow
    ? await dialog.showMessageBox(mainWindow, options)
    : await dialog.showMessageBox(options);
  return result.response === 1 ? 'confirm' : 'cancel';
}

/** Runs the bundled `ah` with an argument vector, bounded to 10 s. */
const runAh: AhRunner = args =>
  new Promise(resolve => {
    execFile(
      getAhBinaryPath(),
      [...args],
      { timeout: 10_000, windowsHide: true },
      (error, stdout, stderr) => {
        const code = error && typeof error.code === 'number' ? error.code : error ? null : 0;
        resolve({ exitCode: code, stdout: String(stdout), stderr: String(stderr) });
      },
    );
  });

/**
 * Opens a link in the app's window (the app surface). `noticeShown` is set
 * when the caller already told the user why a TUI link opened here.
 */
function openLinkInApp(url: string, { noticeShown }: { noticeShown: boolean }): void {
  const result = parseAgentHarborUrl(url);
  if (!result.success) {
    // Unknown and malformed links open nothing (Handling-AH-URL-Scheme.md
    // "Reject unknown hosts/components"); the window keeps its view. A refused
    // portal link tells the user why (AUL-AREQ1); the notice text is fixed, so
    // it never echoes the link's own text.
    console.error(`[main] Invalid deep link URL (${result.code}): ${result.error}`);
    if (isPortalLink(url)) {
      showLinkNotice(
        'Agent Harbor did not open that link. Portal links name one page, for example portal/account-limits.',
      );
    }
    return;
  }

  // "Open IDE": the session's workspace in an editor, not the task page
  // (AUL-AREQ3). The window keeps its view.
  if (result.action.type === 'task' && result.action.editor) {
    const outcome = editorLinks.open(result.action.editor);
    console.log(`[main] Editor link for ${result.action.editor.sessionId}: ${outcome}`);
    return;
  }

  // Log TUI flag for future implementation
  if (result.action.type === 'task' && (result.action as TaskUrlAction).launchTui) {
    console.log('[main] TUI launch requested (not yet implemented)');
  }

  // A link that asked for the TUI opens in the app with a notice (AUL-AREQ2,
  // fail-soft). The notice is shown, never dropped, and only once.
  if (result.notice && !noticeShown) {
    console.log(`[main] Deep link opened in ${result.surface} instead: ${result.notice.message}`);
    showLinkNotice(result.notice.message);
  }

  const route = getWebuiRoute(result.action);
  console.log(`[main] Parsed deep link -> route: ${route}`);
  navigateToRoute(route);
}

/** The OS, the user and the app's daemon, for "Open IDE" links on `webuiBase`. */
function editorLaunchDeps(webuiBase: string): EditorLaunchDeps {
  const request = async (path: string, init?: RequestInit): Promise<Response> => {
    const response = await fetch(`${webuiBase}${path}`, {
      ...init,
      signal: AbortSignal.timeout(15_000),
    });
    if (!response.ok) throw new Error(`HTTP ${response.status} from ${path}`);
    return response;
  };
  const messageBox = (options: Electron.MessageBoxOptions) =>
    mainWindow ? dialog.showMessageBox(mainWindow, options) : dialog.showMessageBox(options);
  return {
    getJson: async path => (await request(path)).json(),
    putJson: async (path, body) => {
      await request(path, {
        method: 'PUT',
        headers: { 'content-type': 'application/json' },
        body: JSON.stringify(body),
      });
    },
    openExternal: url => shell.openExternal(url),
    installedEditors: () =>
      EDITORS.filter(editor => app.getApplicationNameForProtocol(`${editor.scheme}://`) !== '').map(
        editor => editor.id,
      ),
    askEditor: async (installed: EditorId[]) => {
      const choices = EDITORS.filter(editor => installed.includes(editor.id));
      const { response } = await messageBox({
        type: 'question',
        message: 'Which editor should Agent Harbor open sessions in?',
        detail:
          'Agent Harbor remembers your choice. You can change it in the Open IDE menu of a task page.',
        buttons: [...choices.map(editor => editor.label), 'Cancel'],
        defaultId: 0,
        cancelId: choices.length,
      });
      return choices[response]?.id ?? null;
    },
    showMessage: async (message, buttons) => {
      const { response } = await messageBox({
        type: 'info',
        message,
        buttons,
        defaultId: 0,
        cancelId: buttons.length - 1,
      });
      return response;
    },
    copyText: text => clipboard.writeText(text),
    openTaskPage: sessionId => navigateToRoute(`/tasks/${encodeURIComponent(sessionId)}`),
  };
}

/** "Open IDE" links, run once the app knows its WebUI (AUL-AREQ3). */
const editorLinks = new EditorLinkDispatcher(
  (request, webuiBase) => openSessionInEditor(request, editorLaunchDeps(webuiBase)),
  () =>
    showLinkNotice(
      'Agent Harbor could not open the editor: its WebUI did not start. Open the app and try again.',
    ),
);

/** Tell the user about a link event (a fallback or a refusal). */
function showLinkNotice(body: string): void {
  const outcome = showNotification({ title: 'Agent Harbor', body });
  if (!outcome.success) {
    console.warn(`[main] Could not show link notice: ${outcome.error}`);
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

// The About panel shows `<version> (<revision>)`, the value the Background
// Process status and the Health window report (specs/Packaging.md § "Version
// and revision stamp"): macOS renders `version` in parentheses after
// `applicationVersion`.
app.setAboutPanelOptions({
  applicationVersion: app.getVersion(),
  version: readSourceRevision(app.getAppPath()),
});

ipcMain.handle('get-platform', () => {
  return process.platform;
});

// The WebUI's `ui.motion` / `ui.motionSpeed` for the wizard and the Health page,
// `file://` pages that cannot read the WebUI's store (Design-System.md § Motion).
ipcMain.handle('ui:motion', () => readWebuiMotion(mainWindow));

// Notification Routing A.10a: the OS lock state and idle time the WebUI's
// attention report carries (main/attention.ts). powerMonitor is usable only
// once the app is ready; the renderer reads it through one narrow bridge.
let osAttention: { current(): OsAttention; stop(): void } | null = null;
app.whenReady().then(() => {
  osAttention = startOsAttention(powerMonitor, process.platform, state => {
    if (mainWindow && !mainWindow.isDestroyed()) {
      mainWindow.webContents.send('attention:changed', state);
    }
  });
});
app.on('will-quit', () => osAttention?.stop());
ipcMain.handle(
  'attention:current',
  () => osAttention?.current() ?? { locked: null, idleSecs: null },
);

// The WebUI's theme bar colours (window-controls.ts): the Windows and Linux
// overlay is repainted with them, so the controls sit on the top bar's colour
// in every theme. Only the main window's page is listened to.
ipcMain.on(TITLE_BAR_COLORS_CHANNEL, (event, value: unknown) => {
  const window = mainWindow;
  if (!window || window.isDestroyed() || event.sender !== window.webContents) return;
  const colors = parseTitleBarColors(value);
  if (!colors) return;
  titleBarColors = colors;
  if (windowFrame === 'overlay' && overlayTakesColors(process.platform)) {
    window.setTitleBarOverlay(colors);
  }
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
        inboxNotifier?.start(webuiUrl);
        editorLinks.webuiReady(webuiUrl);
      }
    } else {
      launcherFeedbackFeed?.stop();
      inboxNotifier?.stop();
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

    // The tray icon and launcher hotkeys live in the resident Tier-1
    // launcher; make sure it is registered for login and running. A packaged
    // app also reports a missing, failed or stopped one, and its Help menu
    // gets "Background Process Status…" (specs/Agent-Harbor-GUI.md §
    // "Background Process Problems"). This returns without waiting for it.
    const backgroundProcessStatus = startBackgroundProcess({
      ahBinary: getAhBinaryPath(),
      // An AppImage runs from a temporary mount; relaunch it through the
      // image itself. A development build has no executable of its own.
      appBinary: app.isPackaged ? (process.env['APPIMAGE'] ?? process.execPath) : undefined,
    });

    // Create application menu. The Windows updater's item lives in its Help
    // menu, so the menu is rebuilt whenever that item changes.
    const menuActions: ApplicationMenuActions = {
      openAccountLimits: () => openAccountLimits(),
      openHealth: () => openHealthWindow(),
      showBackgroundProcessStatus: backgroundProcessStatus
        ? () => void backgroundProcessStatus.showDialog()
        : undefined,
      updateMenuItem: () => windowsUpdater?.menuItem() ?? null,
    };
    createApplicationMenu(menuActions);
    // Updates of the installed Windows app (specs/Packaging.md § "Windows
    // Updates"); `null` everywhere else.
    windowsUpdater = startWindowsUpdater({
      app,
      dialog,
      getWindow: () => mainWindow,
      notify: showNotification,
      ahBinary: getAhBinaryPath(),
      memory: {
        get: () => (store?.get(LAST_UPDATE_RESULT_KEY) as string | undefined) ?? null,
        set: finishedAt => store?.set(LAST_UPDATE_RESULT_KEY, finishedAt),
      },
      onChange: () => createApplicationMenu(menuActions),
    });
    // Turning account limits notifications on or off, or pinning an account,
    // through the app takes effect at once.
    onGuiConfigChange(syncAccountLimitsNotifications);
    console.log('[main] Application menu initialized');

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

    // Health page IPC (M9): the window itself opens from the menu.
    setupHealthIpcHandlers();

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
      const urlArg = findDeepLinkInArgv(process.argv);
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
  windowsUpdater?.stop();
  launcherFeedbackFeed?.stop();
  inboxNotifier?.stop();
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
