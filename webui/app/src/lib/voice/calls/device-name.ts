/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * "This device's name" (specs/WebUI-PRD.md WCALL-AREQ2; Voice-Channel.md
 * § Surface capabilities: "The user can name and correct each surface in
 * Settings → Calls"). It is kept per browser, so every tab of the browser
 * declares it as its surface's label; by default it is the browser and the
 * OS ("Firefox on Linux"). Saving it also declares it to the hub at once, so
 * "Answered on …" uses it without waiting for the next ring.
 */

/** The key of the name in the browser's `localStorage`. */
export const DEVICE_NAME_KEY = 'ah.calls.device-name';

/** The longest name kept, in characters. */
export const MAX_DEVICE_NAME = 80;

/** The saved name, or `undefined` when none is saved (or storage is refused). */
export function readDeviceName(storage: Storage | undefined): string | undefined {
  try {
    const name = storage?.getItem(DEVICE_NAME_KEY)?.trim();
    return name ? name : undefined;
  } catch {
    return undefined;
  }
}

export interface DeviceNameService {
  /** The name in use: the saved one, or the default. */
  current(): string;
  /** The default name: the browser and the OS. */
  defaultName: string;
  /** Saves `name` (empty: back to the default) and declares it to the hub. */
  save(name: string): Promise<void>;
}

export interface DeviceNameOptions {
  storage?: Storage | undefined;
  defaultName: string;
  /** Declares the label to the hub for this tab's surface. */
  declare?: ((label: string) => Promise<unknown>) | undefined;
}

export function createDeviceNameService(options: DeviceNameOptions): DeviceNameService {
  return {
    defaultName: options.defaultName,
    current: () => readDeviceName(options.storage) ?? options.defaultName,
    async save(name) {
      const trimmed = name.trim().slice(0, MAX_DEVICE_NAME);
      try {
        if (trimmed) options.storage?.setItem(DEVICE_NAME_KEY, trimmed);
        else options.storage?.removeItem(DEVICE_NAME_KEY);
      } catch {
        // Storage refused (a private window): the name lasts this page only.
      }
      await options.declare?.(trimmed || options.defaultName);
    },
  };
}
