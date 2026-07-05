/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { expect, test } from '@playwright/test';
import {
  SUPPORTED_CHROMIUM_MAJOR_RANGE,
  buildUnsupportedBrowserVersionMessage,
  detectAutomationBrowserRuntime,
  isSupportedAutomationBrowserRuntime,
  parseBrowserVersion,
} from '../runtime.js';

test.describe('browser runtime awareness', () => {
  test('parses representative Chromium and Electron versions', () => {
    expect(parseBrowserVersion('Chromium 131.0.6778.85')).toMatchObject({
      major: 131,
      minor: 0,
      patch: 6778,
      build: 85,
    });

    expect(parseBrowserVersion('Electron 33.4.11')).toMatchObject({
      major: 33,
      minor: 4,
      patch: 11,
    });

    expect(parseBrowserVersion('  Chrome/133.0.6943.54  ').raw).toBe('Chrome/133.0.6943.54');
  });

  test('accepts supported runtimes at both range boundaries', () => {
    const minSupported = detectAutomationBrowserRuntime({
      chrome: '130.0.6723.191',
      electron: '33.4.11',
    });
    expect(isSupportedAutomationBrowserRuntime(minSupported)).toBe(true);

    const maxSupported = detectAutomationBrowserRuntime({
      chrome: '146.0.7480.0',
      electron: '41.3.0',
    });
    expect(isSupportedAutomationBrowserRuntime(maxSupported)).toBe(true);
  });

  test('rejects runtimes outside the supported major range', () => {
    const priorChromium = process.env.AH_AUTOMATION_CHROMIUM_VERSION_OVERRIDE;
    delete process.env.AH_AUTOMATION_CHROMIUM_VERSION_OVERRIDE;
    try {
      const supported = detectAutomationBrowserRuntime({
        chrome: '131.0.6778.85',
        electron: '33.4.11',
      });
      expect(isSupportedAutomationBrowserRuntime(supported)).toBe(true);

      const unsupportedLow = detectAutomationBrowserRuntime({
        chrome: '129.0.6668.58',
        electron: '32.2.1',
      });
      expect(isSupportedAutomationBrowserRuntime(unsupportedLow)).toBe(false);
      expect(
        buildUnsupportedBrowserVersionMessage(unsupportedLow, SUPPORTED_CHROMIUM_MAJOR_RANGE),
      ).toContain('130-146');

      const unsupportedHigh = detectAutomationBrowserRuntime({
        chrome: '147.0.7488.0',
        electron: '42.0.0',
      });
      expect(isSupportedAutomationBrowserRuntime(unsupportedHigh)).toBe(false);
      expect(buildUnsupportedBrowserVersionMessage(unsupportedHigh)).toContain(
        'Chromium 147.0.7488.0',
      );
    } finally {
      if (priorChromium !== undefined) {
        process.env.AH_AUTOMATION_CHROMIUM_VERSION_OVERRIDE = priorChromium;
      }
    }
  });

  test('rejects ambiguous version strings', () => {
    expect(() => parseBrowserVersion('Chromium 131.0.6778.85.1')).toThrow(
      'Unable to parse browser version',
    );
    expect(() => parseBrowserVersion('Chromium 131..6778')).toThrow(
      'Unable to parse browser version',
    );
    expect(() => parseBrowserVersion('Chromium stable')).toThrow('Unable to parse browser version');
  });

  test('requires an actual Chromium version when not running under Electron', () => {
    const priorChromium = process.env.AH_AUTOMATION_CHROMIUM_VERSION_OVERRIDE;
    delete process.env.AH_AUTOMATION_CHROMIUM_VERSION_OVERRIDE;
    try {
      expect(() => detectAutomationBrowserRuntime({ electron: '33.4.11' })).toThrow(
        'Unable to detect Chromium version from process.versions.chrome',
      );
    } finally {
      if (priorChromium !== undefined) {
        process.env.AH_AUTOMATION_CHROMIUM_VERSION_OVERRIDE = priorChromium;
      }
    }
  });

  test('environment overrides take precedence over process.versions snapshots', () => {
    const priorChromium = process.env.AH_AUTOMATION_CHROMIUM_VERSION_OVERRIDE;
    const priorElectron = process.env.AH_AUTOMATION_ELECTRON_VERSION_OVERRIDE;
    process.env.AH_AUTOMATION_CHROMIUM_VERSION_OVERRIDE = '133.0.6943.54';
    process.env.AH_AUTOMATION_ELECTRON_VERSION_OVERRIDE = '34.1.0';

    try {
      const runtime = detectAutomationBrowserRuntime({
        chrome: '131.0.6778.85',
        electron: '33.4.11',
      });

      expect(runtime.chromium.raw).toBe('133.0.6943.54');
      expect(runtime.chromium.major).toBe(133);
      expect(runtime.electron?.raw).toBe('34.1.0');
    } finally {
      if (priorChromium === undefined) {
        delete process.env.AH_AUTOMATION_CHROMIUM_VERSION_OVERRIDE;
      } else {
        process.env.AH_AUTOMATION_CHROMIUM_VERSION_OVERRIDE = priorChromium;
      }
      if (priorElectron === undefined) {
        delete process.env.AH_AUTOMATION_ELECTRON_VERSION_OVERRIDE;
      } else {
        process.env.AH_AUTOMATION_ELECTRON_VERSION_OVERRIDE = priorElectron;
      }
    }
  });
});
