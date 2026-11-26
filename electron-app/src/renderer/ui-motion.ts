/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The WebUI's motion settings in the app's own renderer windows, the
 * onboarding wizard and the Health page (specs/Design-System/Design-System.md
 * § Motion, "Other surfaces"). They are `file://` pages, whose store is not
 * the WebUI's, so the preload's `uiMotion()` asks the main process for the
 * WebUI's `ui.motion` and `ui.motionSpeed` (main/ui-motion.ts) and this shows
 * them through the WebUI's one motion switch (`lib/motion`), which marks the
 * root (`data-motion`, `--motion-scale`) and follows the OS for `system`.
 * The values are also kept in the page's own store, so the next window opens
 * in them before the main process answers.
 */

import { setMotionSetting, setMotionSpeed } from '@agent-harbor/webui-shared/lib/motion';
import {
  parseMotionSetting,
  parseMotionSpeed,
} from '@agent-harbor/webui-shared/lib/motion-setting';

/** Shows the WebUI's motion settings; leaves the page's own on any failure. */
export async function followWebuiMotion(read: (() => Promise<unknown>) | undefined): Promise<void> {
  if (!read) return;
  try {
    const reply = (await read()) as { motion?: unknown; motionSpeed?: unknown } | null;
    if (!reply) return;
    setMotionSetting(parseMotionSetting(typeof reply.motion === 'string' ? reply.motion : null));
    setMotionSpeed(
      parseMotionSpeed(typeof reply.motionSpeed === 'string' ? reply.motionSpeed : null),
    );
  } catch {
    // The page keeps the motion it shows (its own store, else `system`).
  }
}
