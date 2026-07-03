/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Runtime browser-version detection and support-range enforcement for the
 * Electron-hosted automation browser.
 */

export interface BrowserVersion {
  raw: string;
  major: number;
  minor: number;
  patch: number;
  build?: number;
}

export interface BrowserMajorRange {
  min: number;
  max: number;
}

export interface AutomationBrowserRuntime {
  browserFamily: 'chromium';
  chromium: BrowserVersion;
  electron?: BrowserVersion;
}

export interface ProcessVersionsSnapshot {
  chrome?: string;
  electron?: string;
}

export const SUPPORTED_CHROMIUM_MAJOR_RANGE: BrowserMajorRange = Object.freeze({
  // The lower bound is the oldest Chromium whose selectors we still observe; the
  // upper bound must include the Chromium major shipped by the Electron Agent
  // Harbor actually runs (Electron 41 → Chromium 146), per the "detect + support
  // the running version, do not pin" principle. A range that excludes the shipped
  // runtime would reject Agent Harbor's own automation browser.
  min: 130,
  max: 146,
});

const CHROMIUM_VERSION_OVERRIDE_ENV = 'AH_AUTOMATION_CHROMIUM_VERSION_OVERRIDE';
const ELECTRON_VERSION_OVERRIDE_ENV = 'AH_AUTOMATION_ELECTRON_VERSION_OVERRIDE';

export function formatBrowserMajorRange(range: BrowserMajorRange): string {
  return `${range.min}-${range.max}`;
}

export function parseBrowserVersion(raw: string): BrowserVersion {
  const trimmed = raw.trim();
  const versionToken = trimmed.split(/[^\d.]+/).find(token => token.split('.').length >= 3);
  if (!versionToken) {
    throw new Error(`Unable to parse browser version from "${raw}"`);
  }

  const parts = versionToken.split('.');
  if (
    !(parts.length === 3 || parts.length === 4) ||
    parts.some(part => part.length === 0 || !/^\d+$/.test(part))
  ) {
    throw new Error(`Unable to parse browser version from "${raw}"`);
  }

  const [major, minor, patch, build] = parts;
  return {
    raw: trimmed,
    major: Number.parseInt(major, 10),
    minor: Number.parseInt(minor, 10),
    patch: Number.parseInt(patch, 10),
    build: build === undefined ? undefined : Number.parseInt(build, 10),
  };
}

export function detectAutomationBrowserRuntime(
  snapshot: ProcessVersionsSnapshot = process.versions,
): AutomationBrowserRuntime {
  const chromiumRaw = process.env[CHROMIUM_VERSION_OVERRIDE_ENV] ?? snapshot.chrome;
  if (!chromiumRaw) {
    throw new Error(
      `Unable to detect Chromium version from process.versions.chrome; set ${CHROMIUM_VERSION_OVERRIDE_ENV} when testing outside Electron`,
    );
  }
  const electronRaw = process.env[ELECTRON_VERSION_OVERRIDE_ENV] ?? snapshot.electron;

  return {
    browserFamily: 'chromium',
    chromium: parseBrowserVersion(chromiumRaw),
    electron: electronRaw ? parseBrowserVersion(electronRaw) : undefined,
  };
}

export function isSupportedAutomationBrowserRuntime(
  runtime: AutomationBrowserRuntime,
  supportedRange: BrowserMajorRange = SUPPORTED_CHROMIUM_MAJOR_RANGE,
): boolean {
  return (
    runtime.chromium.major >= supportedRange.min && runtime.chromium.major <= supportedRange.max
  );
}

export function buildUnsupportedBrowserVersionMessage(
  runtime: AutomationBrowserRuntime,
  supportedRange: BrowserMajorRange = SUPPORTED_CHROMIUM_MAJOR_RANGE,
): string {
  const electronSuffix = runtime.electron ? ` (Electron ${runtime.electron.raw})` : '';
  return (
    `Unsupported automation browser runtime: Chromium ${runtime.chromium.raw}${electronSuffix}. ` +
    `Supported Chromium major range is ${formatBrowserMajorRange(supportedRange)}. ` +
    'Update Agent Harbor/Electron, use a supported package build, or refresh the adapter ' +
    'observations/selectors for this runtime before retrying.'
  );
}
