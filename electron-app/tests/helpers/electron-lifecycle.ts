/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import type { ElectronApplication } from 'playwright';

export const ELECTRON_LAUNCH_TIMEOUT_MS = 90_000;
export const ELECTRON_TEST_TIMEOUT_MS = 120_000;

const ELECTRON_CLOSE_TIMEOUT_MS = 10_000;

export async function closeElectronApp(app: ElectronApplication | undefined): Promise<void> {
  if (!app) {
    return;
  }

  const closeResult = app.close().then(
    () => true,
    () => false,
  );
  const closed = await Promise.race([
    closeResult,
    new Promise<boolean>(resolve => setTimeout(() => resolve(false), ELECTRON_CLOSE_TIMEOUT_MS)),
  ]);

  if (!closed) {
    app.process().kill();
  }
}
