/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * System Tray Integration for Agent Harbor Electron App (M5)
 *
 * This module provides system tray functionality including:
 * - Tray icon that appears when the app is running
 * - Context menu with Show Window, Start/Stop WebUI, Quit options
 * - Dynamic icon updates based on WebUI status (ready/stopped/error)
 * - Click-to-show/focus main window behavior
 *
 * Platform considerations:
 * - macOS: Uses grayscale/template icons for proper menu bar appearance
 * - Windows: Uses 16x16/32x32 colored icons
 * - Linux: Uses standard PNG icons
 *
 * @see https://www.electronjs.org/docs/latest/api/tray
 * @see https://www.electronjs.org/docs/latest/api/native-image
 */

import { Tray, Menu, nativeImage, nativeTheme, app, MenuItemConstructorOptions } from 'electron';
import { join, dirname } from 'path';
import { fileURLToPath } from 'url';
import { existsSync } from 'fs';
import type { WebuiStatus } from './ah-webui-subprocess';
import {
  ACTIVITY_PERIOD_MS,
  buildActivitySvg,
  classifyActivity,
  formatTooltip,
  type ActivityState,
  type TrayActivity,
  type TrayFeedbackEntry,
  feedbackMenuSection,
  fleetMenuSection,
} from './tray-activity';

// ES module equivalent of __dirname
const __dirname = dirname(fileURLToPath(import.meta.url));

// Module state
let tray: Tray | null = null;
let currentStatus: WebuiStatus = 'stopped';

// Activity state — populated by updateTrayActivity() once the WebUI is ready.
// When `null`, the tray falls back to the legacy status icon. This lets the
// activity feed (REST + SSE consumer in the main process) drive the tray
// without the tray module needing to know about its data source.
let currentActivity: TrayActivity | null = null;
// Feedback announcements delivered to the tray channel (see
// `tray-feedback-feed.ts`); rendered as a menu section.
let currentFeedback: TrayFeedbackEntry[] = [];
let onOpenFeedback: ((link: string) => void) | null = null;
let currentActivityState: ActivityState | null = null;
// Animation timer + monotonic phase clock. We keep a single timer for the
// whole tray; it ticks only while the current state's period is non-null.
let animationTimer: NodeJS.Timeout | null = null;
let animationStartMs = 0;
// Frame budget: we redraw at ~12 fps for breathing animations. The pulse
// curves are slow (≥1300ms period), so 12 fps is plenty smooth and keeps
// CPU usage negligible.
const ANIMATION_FPS = 12;

// Callbacks for menu actions (to be set by the main process)
let onStartWebui: (() => Promise<void>) | null = null;
let onStopWebui: (() => void) | null = null;
let onShowWindow: (() => void) | null = null;
let onQuitApp: (() => void) | null = null;

/**
 * Tray icon paths - will be populated based on platform.
 * Icons should be:
 * - macOS: 16x16 or 22x22 template images (grayscale with alpha)
 * - Windows: 16x16 or 32x32 ICO or PNG
 * - Linux: 16x16 to 48x48 PNG
 */
interface TrayIconPaths {
  ready: string;
  stopped: string;
  error: string;
  starting: string;
}

/**
 * Get the path to the tray icons directory.
 * In packaged app, icons are in resources/tray-icons/
 * In development, they're in assets/tray-icons/
 */
function getTrayIconsDir(): string {
  if (app.isPackaged) {
    return join(process.resourcesPath, 'tray-icons');
  }
  // Development: relative to electron-app directory
  // __dirname is dist-electron/main, so go up 2 levels to electron-app
  return join(__dirname, '..', '..', 'assets', 'tray-icons');
}

/**
 * Get platform-appropriate icon suffix.
 * On macOS, we prefer template images for proper dark/light mode support.
 */
function getIconSuffix(): string {
  if (process.platform === 'darwin') {
    return 'Template.png'; // macOS template images are grayscale with alpha
  }
  return '.png';
}

/**
 * Get the paths to all tray icons.
 */
function getTrayIconPaths(): TrayIconPaths {
  const dir = getTrayIconsDir();
  const suffix = getIconSuffix();

  return {
    ready: join(dir, `tray-ready${suffix}`),
    stopped: join(dir, `tray-stopped${suffix}`),
    error: join(dir, `tray-error${suffix}`),
    starting: join(dir, `tray-starting${suffix}`),
  };
}

/**
 * Create a simple colored circle icon programmatically.
 * This is used as a fallback when PNG icon files don't exist.
 *
 * @param color - The fill color for the circle (CSS color string)
 * @param size - The icon size in pixels (default 16 for standard tray icon)
 * @returns NativeImage containing the generated icon
 *
 * The icon is generated as a simple filled circle with:
 * - Transparent background
 * - Solid colored circle in the center
 * - 1px padding around the circle for better visual appearance
 */
function createCircleIcon(color: string, size: number = 16): Electron.NativeImage {
  // Create a data URL with an SVG circle
  // This approach works cross-platform and supports transparency
  const padding = 1;
  const radius = (size - padding * 2) / 2;
  const cx = size / 2;
  const cy = size / 2;

  const svg = `
    <svg width="${size}" height="${size}" xmlns="http://www.w3.org/2000/svg">
      <circle cx="${cx}" cy="${cy}" r="${radius}" fill="${color}"/>
    </svg>
  `.trim();

  // Convert SVG to base64 data URL
  const base64 = Buffer.from(svg).toString('base64');
  const dataUrl = `data:image/svg+xml;base64,${base64}`;

  return nativeImage.createFromDataURL(dataUrl);
}

/**
 * Create a macOS-appropriate template icon.
 * Template icons should be grayscale with alpha channel.
 * The system will tint them appropriately for light/dark mode.
 *
 * @param intensity - Brightness level (0-255), where 0 is black and 255 is white
 * @param size - The icon size in pixels
 * @returns NativeImage containing the generated template icon
 */
function createTemplateIcon(intensity: number, size: number = 16): Electron.NativeImage {
  const padding = 1;
  const radius = (size - padding * 2) / 2;
  const cx = size / 2;
  const cy = size / 2;

  // For template images, use grayscale colors
  // The alpha channel determines visibility, the grayscale value determines tinting
  const gray = Math.round(intensity);
  const color = `rgb(${gray}, ${gray}, ${gray})`;

  const svg = `
    <svg width="${size}" height="${size}" xmlns="http://www.w3.org/2000/svg">
      <circle cx="${cx}" cy="${cy}" r="${radius}" fill="${color}"/>
    </svg>
  `.trim();

  const base64 = Buffer.from(svg).toString('base64');
  const dataUrl = `data:image/svg+xml;base64,${base64}`;

  const image = nativeImage.createFromDataURL(dataUrl);

  // Mark as template image for macOS (affects how the system renders it)
  image.setTemplateImage(true);

  return image;
}

/**
 * Color definitions for each WebUI status state.
 * These colors provide clear visual feedback about the WebUI state.
 */
const STATUS_COLORS: Record<WebuiStatus, string> = {
  ready: '#22c55e', // Green - running normally
  stopped: '#6b7280', // Gray - not running
  error: '#ef4444', // Red - error state
  starting: '#f59e0b', // Amber - starting up
  restarting: '#f59e0b', // Amber - restarting
};

/**
 * Template icon intensity values for macOS.
 * Higher values appear lighter in the menu bar.
 */
const STATUS_INTENSITY: Record<WebuiStatus, number> = {
  ready: 64, // Darker (more prominent)
  stopped: 180, // Lighter (less prominent)
  error: 32, // Very dark (attention-grabbing)
  starting: 128, // Medium
  restarting: 128, // Medium
};

/**
 * Get the appropriate icon for the given status.
 * Tries to load from file first, falls back to programmatic generation.
 *
 * @param status - The WebUI status
 * @returns NativeImage for the tray icon
 */
function getIconForStatus(status: WebuiStatus): Electron.NativeImage {
  const iconPaths = getTrayIconPaths();

  // Map status to icon file (restarting uses starting icon)
  const statusKey = status === 'restarting' ? 'starting' : status;
  const iconPath = iconPaths[statusKey];

  // Try to load from file first
  if (iconPath && existsSync(iconPath)) {
    const icon = nativeImage.createFromPath(iconPath);
    if (!icon.isEmpty()) {
      // Mark as template on macOS if using template naming
      if (process.platform === 'darwin' && iconPath.includes('Template')) {
        icon.setTemplateImage(true);
      }
      return icon;
    }
  }

  // Fall back to programmatic icon generation
  const size = process.platform === 'darwin' ? 16 : 16;

  if (process.platform === 'darwin') {
    // Use template icons on macOS for proper menu bar integration
    return createTemplateIcon(STATUS_INTENSITY[status], size);
  }

  // Use colored icons on Windows/Linux
  return createCircleIcon(STATUS_COLORS[status], size);
}

// ============================================================================
// Activity icon rendering (animated)
// ============================================================================

/**
 * Tray icon size used for the animated activity icon. macOS menu bars render
 * crisply at 22px (the system upscales to retina); Windows/Linux notification
 * areas typically scale 16–22px PNGs reasonably.
 */
const ACTIVITY_ICON_SIZE = 22;

/**
 * Pick the dot color for the activity icon. On macOS we follow the menu-bar
 * grayscale convention — render the constellation in black on light
 * appearance and white in dark, with the small colored badge as the only
 * remaining hue. The state info is still conveyed by fill level (closeness
 * to target) and pulse cadence (urgency).
 *
 * On Linux/Windows we keep state colors. Their tray/notification areas
 * tolerate (and often expect) colored indicators.
 *
 * Returns `undefined` on non-macOS, signalling the renderer to fall back
 * to the per-state color.
 */
function activityDotColorForPlatform(): string | undefined {
  if (process.platform !== 'darwin') return undefined;
  return nativeTheme.shouldUseDarkColors ? '#ffffff' : '#000000';
}

/**
 * Render the activity icon at a given animation phase and return a NativeImage
 * suitable for `tray.setImage()`. We always ship as non-template — even on
 * macOS — because the badge carries color (Bartender/Dropbox pattern). The
 * constellation itself is rendered in monochrome on macOS via
 * `monochromeColor`, so the overall icon still respects the menu-bar
 * convention while keeping the badge readable.
 */
function renderActivityIcon(
  activity: TrayActivity,
  state: ActivityState,
  phase: number,
): Electron.NativeImage {
  const monochromeColor = activityDotColorForPlatform();
  const opts: { size: number; phase: number; monochromeColor?: string } = {
    size: ACTIVITY_ICON_SIZE,
    phase,
  };
  if (monochromeColor !== undefined) opts.monochromeColor = monochromeColor;
  const svg = buildActivitySvg(activity, state, opts);
  const dataUrl = `data:image/svg+xml;base64,${Buffer.from(svg).toString('base64')}`;
  const image = nativeImage.createFromDataURL(dataUrl);
  if (process.platform === 'darwin') {
    image.setTemplateImage(false);
  }
  return image;
}

/** True when the WebUI is ready and we have an activity snapshot to render. */
function shouldRenderActivity(): boolean {
  return currentStatus === 'ready' && currentActivity !== null && currentActivityState !== null;
}

/**
 * Compute the animation phase (0..1) for the current state at the given
 * absolute timestamp. Returns 0 (full brightness) when the state has no
 * pulse — callers can short-circuit timer scheduling for these states.
 */
function computePhase(state: ActivityState, nowMs: number): number {
  const period = ACTIVITY_PERIOD_MS[state];
  if (period === null) return 0;
  const elapsed = nowMs - animationStartMs;
  return (((elapsed % period) + period) % period) / period;
}

function stopAnimationTimer(): void {
  if (animationTimer !== null) {
    clearInterval(animationTimer);
    animationTimer = null;
  }
}

/**
 * (Re)start the animation timer for the current state. No-op when the state
 * doesn't pulse — we render a single static frame and stop the timer to keep
 * idle CPU at zero.
 */
function ensureAnimationTimer(): void {
  if (!tray || !shouldRenderActivity()) {
    stopAnimationTimer();
    return;
  }

  const state = currentActivityState!;
  const period = ACTIVITY_PERIOD_MS[state];

  // Static state — render once, drop the timer.
  if (period === null) {
    stopAnimationTimer();
    drawActivityFrame();
    return;
  }

  // Already animating — leave the existing timer alone (changing it would
  // jank the animation). The interval is fixed by ANIMATION_FPS; only the
  // phase computation depends on the current state's period.
  if (animationTimer !== null) return;

  animationStartMs = Date.now();
  drawActivityFrame();
  animationTimer = setInterval(drawActivityFrame, Math.round(1000 / ANIMATION_FPS));
}

function drawActivityFrame(): void {
  if (!tray || !shouldRenderActivity()) return;

  // Re-classify on each tick so time-dependent states (idleFresh →
  // idleSettling → idleCalm) can transition autonomously without waiting on
  // the data feed to push new snapshots. When the state changes mid-animation
  // we restart the timer so the new period takes effect (and stop it
  // entirely if we just hit a static state).
  const now = Date.now();
  const newState = classifyActivity(currentActivity!, now);
  if (newState !== currentActivityState) {
    currentActivityState = newState;
    if (tray) tray.setToolTip(formatTooltip(currentActivity!, newState));
    const newPeriod = ACTIVITY_PERIOD_MS[newState];
    if (newPeriod === null) {
      stopAnimationTimer();
    } else {
      // Reset the phase clock so the new pulse starts at full brightness.
      animationStartMs = now;
    }
  }

  const phase = computePhase(currentActivityState!, now);
  const icon = renderActivityIcon(currentActivity!, currentActivityState!, phase);
  tray.setImage(icon);
}

/**
 * Build the context menu for the tray icon.
 * The menu contents change based on the current WebUI status.
 *
 * @param status - Current WebUI status
 * @returns Menu to display when tray icon is right-clicked
 */
function buildContextMenu(status: WebuiStatus): Menu {
  const menuItems: MenuItemConstructorOptions[] = [
    {
      label: 'Show Window',
      click: () => {
        if (onShowWindow) {
          onShowWindow();
        }
      },
    },
    { type: 'separator' },
  ];

  // Add Start/Stop WebUI item based on current status
  if (status === 'ready' || status === 'starting' || status === 'restarting') {
    menuItems.push({
      label: status === 'starting' || status === 'restarting' ? 'Starting...' : 'Stop WebUI',
      enabled: status === 'ready', // Disable during startup/restart
      click: () => {
        if (onStopWebui) {
          onStopWebui();
        }
      },
    });
  } else {
    // stopped or error state
    menuItems.push({
      label: 'Start WebUI',
      click: async () => {
        if (onStartWebui) {
          try {
            await onStartWebui();
          } catch (error) {
            console.error('[tray] Failed to start WebUI:', error);
          }
        }
      },
    });
  }

  // Add status indicator (informational, not clickable)
  menuItems.push({
    label: `Status: ${getStatusLabel(status)}`,
    enabled: false,
  });

  // Feedback requests delivered to the tray: announcements that open the
  // Agent Harbor app at the request, which serves it in full. Retracted ones
  // are already gone from `currentFeedback`'s rendering.
  const feedbackRows = feedbackMenuSection(currentFeedback);
  if (feedbackRows.length > 0) {
    menuItems.push({ type: 'separator' });
    for (const row of feedbackRows) {
      const link = row.link;
      menuItems.push({
        label: row.label,
        enabled: row.enabled,
        click: link
          ? () => {
              if (onOpenFeedback) onOpenFeedback(link);
              else if (onShowWindow) onShowWindow();
            }
          : undefined,
      });
    }
  }

  // Fleet-Connect M8: a read-only listing of the machines the tray's numbers
  // now cover. Selecting one opens the WebUI fleet view; nothing here acts on
  // a machine, because the tray is not where a fleet gets administered.
  const fleetRows = currentActivity ? fleetMenuSection(currentActivity) : [];
  if (fleetRows.length > 0) {
    menuItems.push({ type: 'separator' });
    for (const row of fleetRows) {
      menuItems.push({
        label: row.label,
        enabled: row.enabled,
        click: row.deviceName
          ? () => {
              if (onShowWindow) onShowWindow();
            }
          : undefined,
      });
    }
  }

  menuItems.push(
    { type: 'separator' },
    {
      label: 'Quit',
      accelerator: process.platform === 'darwin' ? 'Command+Q' : 'Ctrl+Q',
      click: () => {
        if (onQuitApp) {
          onQuitApp();
        } else {
          app.quit();
        }
      },
    },
  );

  return Menu.buildFromTemplate(menuItems);
}

/**
 * Get a human-readable label for the WebUI status.
 *
 * @param status - The WebUI status
 * @returns Human-readable status label
 */
function getStatusLabel(status: WebuiStatus): string {
  switch (status) {
    case 'ready':
      return 'Running';
    case 'stopped':
      return 'Stopped';
    case 'error':
      return 'Error';
    case 'starting':
      return 'Starting...';
    case 'restarting':
      return 'Restarting...';
    default:
      return 'Unknown';
  }
}

/**
 * Get the tooltip text for the tray icon.
 *
 * @param status - The WebUI status
 * @returns Tooltip string
 */
function getTrayTooltip(status: WebuiStatus): string {
  return `Agent Harbor - WebUI ${getStatusLabel(status)}`;
}

/**
 * Callback interface for tray action handlers.
 * These are provided by the main process to connect tray actions
 * to the appropriate application functionality.
 */
export interface TrayCallbacks {
  /** Called when "Start WebUI" is clicked (or restart after error) */
  onStartWebui: () => Promise<void>;
  /** Called when "Stop WebUI" is clicked */
  onStopWebui: () => void;
  /** Called when "Show Window" is clicked or tray icon is clicked */
  onShowWindow: () => void;
  /** Called when "Quit" is clicked */
  onQuitApp: () => void;
  /**
   * Called with a request's link when a feedback announcement is selected;
   * opens the Agent Harbor app at that request. Falls back to
   * `onShowWindow` when absent.
   */
  onOpenFeedback?: (link: string) => void;
}

/**
 * Create and initialize the system tray icon.
 *
 * This function:
 * 1. Creates the tray icon with the appropriate status icon
 * 2. Sets up the context menu
 * 3. Configures click behavior (show/focus window)
 * 4. Stores callback functions for menu actions
 *
 * @param callbacks - Object containing callback functions for tray actions
 * @param initialStatus - Initial WebUI status (default: 'stopped')
 * @returns The created Tray instance
 *
 * @example
 * ```typescript
 * const tray = createTray({
 *   onStartWebui: async () => { await requestRestartAhWebui(); },
 *   onStopWebui: () => { stopAhWebui(); },
 *   onShowWindow: () => { mainWindow?.show(); mainWindow?.focus(); },
 *   onQuitApp: () => { app.quit(); },
 * });
 * ```
 */
export function createTray(callbacks: TrayCallbacks, initialStatus: WebuiStatus = 'stopped'): Tray {
  // Store callbacks for menu item handlers
  onStartWebui = callbacks.onStartWebui;
  onStopWebui = callbacks.onStopWebui;
  onShowWindow = callbacks.onShowWindow;
  onQuitApp = callbacks.onQuitApp;
  onOpenFeedback = callbacks.onOpenFeedback ?? null;

  // Create the tray with the initial status icon
  const icon = getIconForStatus(initialStatus);
  tray = new Tray(icon);
  currentStatus = initialStatus;

  // Set tooltip
  tray.setToolTip(getTrayTooltip(initialStatus));

  // Set up context menu
  tray.setContextMenu(buildContextMenu(initialStatus));

  // If an activity snapshot was supplied via updateTrayActivity() before the
  // tray existed, draw it now (which also kicks off the animation timer if
  // the state's period is non-null).
  if (shouldRenderActivity()) {
    tray.setToolTip(formatTooltip(currentActivity!, currentActivityState!));
    ensureAnimationTimer();
  }

  // Handle click on tray icon (show/focus window)
  // On macOS, single-click shows the context menu by default,
  // but we also support double-click to show the window.
  // On Windows/Linux, single-click typically shows the window.
  if (process.platform === 'darwin') {
    // macOS: double-click to show window (single-click shows menu)
    tray.on('double-click', () => {
      if (onShowWindow) {
        onShowWindow();
      }
    });
  } else {
    // Windows/Linux: single-click to show window
    tray.on('click', () => {
      if (onShowWindow) {
        onShowWindow();
      }
    });
  }

  // On macOS the dot color depends on the system appearance (black in light
  // mode, white in dark). When the user toggles appearance, redraw the
  // current frame so the icon picks up the new color immediately. The
  // listener is registered exactly once per tray lifecycle.
  if (process.platform === 'darwin') {
    nativeTheme.on('updated', handleNativeThemeUpdated);
  }

  console.log(`[tray] System tray created with status: ${initialStatus}`);

  return tray;
}

/**
 * Repaint the activity icon when macOS appearance changes. The dot color is
 * computed each draw, so we only need to nudge the renderer.
 */
function handleNativeThemeUpdated(): void {
  if (shouldRenderActivity()) drawActivityFrame();
}

/**
 * Update the tray icon and menu based on WebUI status.
 *
 * This should be called whenever the WebUI status changes.
 * It updates:
 * - The tray icon (color/appearance based on status)
 * - The tooltip text
 * - The context menu (Start/Stop button state)
 *
 * @param status - The new WebUI status
 */
export function updateTrayStatus(status: WebuiStatus): void {
  if (!tray) {
    console.warn('[tray] Cannot update status: tray not initialized');
    return;
  }

  // Skip if status hasn't changed
  if (status === currentStatus) {
    return;
  }

  currentStatus = status;

  // The activity icon takes over once the WebUI is ready and we have an
  // activity snapshot. While the WebUI is starting/stopped/erroring, we
  // always show the legacy status icon (and stop any animation).
  if (shouldRenderActivity()) {
    tray.setToolTip(formatTooltip(currentActivity!, currentActivityState!));
    ensureAnimationTimer();
  } else {
    stopAnimationTimer();
    const icon = getIconForStatus(status);
    tray.setImage(icon);
    tray.setToolTip(getTrayTooltip(status));
  }

  // Context menu is always status-driven (Start/Stop/Quit semantics).
  tray.setContextMenu(buildContextMenu(status));

  console.log(`[tray] Status updated to: ${status}`);
}

/**
 * Replace the feedback announcements the tray shows and rebuild its menu.
 *
 * @param entries - The tray feed's current entries (announced and retracted);
 *                  only announced ones are listed.
 */
export function updateTrayFeedback(entries: TrayFeedbackEntry[]): void {
  currentFeedback = entries;
  if (tray && !tray.isDestroyed()) {
    tray.setContextMenu(buildContextMenu(currentStatus));
  }
}

/**
 * Update the animated activity icon with the latest agent count and token
 * rate. The visual layer is fully driven by these snapshots — the data feed
 * (REST polling + SSE events from `ah webui`) lives outside this module.
 *
 * Behavior:
 * - When the WebUI is `ready`, the activity icon replaces the status icon.
 * - When the WebUI is not ready, the snapshot is stored but not drawn (the
 *   status icon stays visible). It will be picked up on the next status
 *   transition to `ready`.
 * - Animation runs only when the classified state's period is non-null;
 *   on-target ("nearTarget") is intentionally static.
 *
 * @param activity - Latest activity snapshot. Pass null to clear and revert
 *                   to the status icon.
 */
export function updateTrayActivity(activity: TrayActivity | null): void {
  if (!tray) {
    // Stash for after createTray runs — but only if non-null. (We don't try
    // to "preserve" a cleared activity; absence is the default state.)
    if (activity) {
      currentActivity = activity;
      currentActivityState = classifyActivity(activity);
    }
    return;
  }

  if (activity === null) {
    currentActivity = null;
    currentActivityState = null;
    stopAnimationTimer();
    if (currentStatus === 'ready') {
      // Fall back to the status icon while no activity feed is available.
      const icon = getIconForStatus(currentStatus);
      tray.setImage(icon);
      tray.setToolTip(getTrayTooltip(currentStatus));
    }
    return;
  }

  const newState = classifyActivity(activity);
  const stateChanged = newState !== currentActivityState;
  currentActivity = activity;
  currentActivityState = newState;

  if (!shouldRenderActivity()) {
    // WebUI not ready yet — store the snapshot, defer drawing.
    return;
  }

  // Tooltip reflects the latest snapshot regardless of whether we redraw.
  tray.setToolTip(formatTooltip(activity, newState));

  if (stateChanged) {
    // State transition can change the period (or move to/from a static
    // state); rebuild the timer.
    stopAnimationTimer();
  }
  ensureAnimationTimer();
}

/**
 * Destroy the system tray icon.
 *
 * This should be called during app shutdown to clean up resources.
 * After calling this, createTray() must be called again to show the tray.
 */
export function destroyTray(): void {
  stopAnimationTimer();
  if (process.platform === 'darwin') {
    nativeTheme.removeListener('updated', handleNativeThemeUpdated);
  }
  if (tray) {
    tray.destroy();
    tray = null;
    currentStatus = 'stopped';
    console.log('[tray] System tray destroyed');
  }

  currentActivity = null;
  currentActivityState = null;

  // Clear callbacks
  onStartWebui = null;
  onStopWebui = null;
  onShowWindow = null;
  onQuitApp = null;
}

/**
 * Get the current tray instance.
 * This can be used for testing or advanced customization.
 *
 * @returns The current Tray instance, or null if not created
 */
export function getTray(): Tray | null {
  return tray;
}

/**
 * Get the current status being displayed in the tray.
 *
 * @returns The current WebuiStatus
 */
export function getCurrentTrayStatus(): WebuiStatus {
  return currentStatus;
}

/**
 * Check if the tray is currently active.
 *
 * @returns true if tray has been created and not destroyed
 */
export function isTrayActive(): boolean {
  return tray !== null && !tray.isDestroyed();
}

// ============================================================================
// Test Utilities
// ============================================================================
// These are exported for unit testing purposes only.
// They allow tests to access internal state and functions.

/**
 * Internal utilities for testing purposes.
 * DO NOT use in production code.
 */
export const __testUtils = {
  /** Get icon for a specific status (for testing icon generation) */
  getIconForStatus,

  /** Build context menu for a specific status (for testing menu structure) */
  buildContextMenu,

  /** Get status label (for testing display strings) */
  getStatusLabel,

  /** Get tooltip text (for testing tooltip format) */
  getTrayTooltip,

  /** Create a colored circle icon (for testing icon generation) */
  createCircleIcon,

  /** Create a template icon (for testing macOS icons) */
  createTemplateIcon,

  /** Get tray icon paths (for testing path resolution) */
  getTrayIconPaths,

  /** Get tray icons directory (for testing path resolution) */
  getTrayIconsDir,

  /** Status colors mapping */
  STATUS_COLORS,

  /** Status intensity mapping (for macOS template icons) */
  STATUS_INTENSITY,

  /** Reset module state (for test cleanup) */
  resetState: () => {
    if (tray && !tray.isDestroyed()) {
      tray.destroy();
    }
    tray = null;
    currentStatus = 'stopped';
    onStartWebui = null;
    onStopWebui = null;
    onShowWindow = null;
    onQuitApp = null;
    onOpenFeedback = null;
    currentFeedback = [];
  },

  /** Get current callbacks (for testing callback registration) */
  getCallbacks: () => ({
    onStartWebui,
    onStopWebui,
    onShowWindow,
    onQuitApp,
  }),
};
