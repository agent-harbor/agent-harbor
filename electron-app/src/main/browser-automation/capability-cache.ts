/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Per-profile record of what each signed-in chat account can do.
 *
 * The browser automation observes two things a profile's name cannot tell:
 *
 * - **the account** behind the profile (its e-mail and subscription plan, read
 *   from the service's own session endpoint), and
 * - **capabilities found missing** (e.g. ChatGPT's "Pro" reasoning level, or
 *   Claude answering "Usage limit reached"), each with the reason and a
 *   cooldown after which it is worth probing again.
 *
 * Both are written to `capabilities.json` in the profile directory, beside the
 * profile's `metadata.json`, so the profile-selection layer can prefer a
 * profile whose account has the capability a request needs, and route around
 * one in cooldown (specs/Agent-Browsers/Agent-Browser-Profiles.md
 * § "Account capabilities"). This module only records; selection reads.
 *
 * The cooldown defaults to {@link DEFAULT_CAPABILITY_COOLDOWN_SECS} and is
 * configurable with `AH_CAPABILITY_COOLDOWN_SECS`.
 */

import { existsSync, readFileSync, renameSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import type { CapabilityNotice } from './adapters/types.js';

/** File name of the record, inside the profile directory. */
export const CAPABILITY_CACHE_FILE = 'capabilities.json';

/**
 * Default cooldown before a capability found missing is probed again: six
 * hours. Quota windows for the capabilities seen so far are daily, weekly or
 * monthly (OpenAI help center, "GPT-6 and other models in ChatGPT" and
 * "ChatGPT Business models and limits", read 2026-12-02), so re-probing more
 * often than a few times a day only spends requests on the same answer, while
 * a day-long cooldown would miss a daily reset by up to a day.
 */
export const DEFAULT_CAPABILITY_COOLDOWN_SECS = 6 * 60 * 60;

/** The account a profile is signed in to, for one service. */
export interface ObservedAccount {
  email?: string;
  /** The service's own plan name, verbatim (e.g. ChatGPT `pro`, `promax`, `free`). */
  plan?: string;
  observedAt: string;
}

/** A capability found missing on a profile's account. */
export interface CapabilityRecord {
  status: 'unavailable';
  reason: CapabilityNotice['reason'];
  requested: string;
  used?: string;
  message: string;
  observedAt: string;
  /** After this instant the capability should be probed again. */
  cooldownUntil: string;
}

/** Everything recorded for one service of one profile. */
export interface ServiceCapabilities {
  account?: ObservedAccount;
  capabilities: Record<string, CapabilityRecord>;
}

/** The `capabilities.json` document. */
export interface CapabilityCacheFile {
  schemaVersion: 1;
  services: Record<string, ServiceCapabilities>;
}

/**
 * The cooldown in seconds, from `AH_CAPABILITY_COOLDOWN_SECS` when it holds a
 * positive integer, otherwise the default.
 */
export function capabilityCooldownSecs(env: NodeJS.ProcessEnv = process.env): number {
  const raw = env.AH_CAPABILITY_COOLDOWN_SECS?.trim();
  if (raw && /^\d+$/.test(raw)) {
    const secs = Number.parseInt(raw, 10);
    if (secs > 0) return secs;
  }
  return DEFAULT_CAPABILITY_COOLDOWN_SECS;
}

/** Read the record of a profile; an absent or unreadable file is an empty record. */
export function readCapabilityCache(profilePath: string): CapabilityCacheFile {
  const empty: CapabilityCacheFile = { schemaVersion: 1, services: {} };
  const file = join(profilePath, CAPABILITY_CACHE_FILE);
  if (!existsSync(file)) return empty;
  try {
    const parsed = JSON.parse(readFileSync(file, 'utf8')) as Partial<CapabilityCacheFile>;
    if (parsed?.schemaVersion !== 1 || typeof parsed.services !== 'object' || !parsed.services) {
      return empty;
    }
    return { schemaVersion: 1, services: parsed.services };
  } catch {
    return empty;
  }
}

function writeCapabilityCache(profilePath: string, cache: CapabilityCacheFile): void {
  const file = join(profilePath, CAPABILITY_CACHE_FILE);
  const tmp = `${file}.${process.pid}.tmp`;
  writeFileSync(tmp, `${JSON.stringify(cache, null, 2)}\n`, { mode: 0o600 });
  renameSync(tmp, file);
}

function serviceEntry(cache: CapabilityCacheFile, service: string): ServiceCapabilities {
  const entry = cache.services[service] ?? { capabilities: {} };
  entry.capabilities ??= {};
  cache.services[service] = entry;
  return entry;
}

/**
 * Record what an automation run observed on a profile: the account, the
 * capabilities found missing (each put on cooldown), and the capabilities
 * found working (their cooldown lifted). Best-effort: a failure to write is
 * logged, never thrown, so it cannot fail the user's request.
 */
export function recordCapabilityObservation(
  profilePath: string,
  service: string,
  observation: {
    account?: Omit<ObservedAccount, 'observedAt'>;
    unavailable?: CapabilityNotice[];
    available?: string[];
  },
  now: Date = new Date(),
  cooldownSecs: number = capabilityCooldownSecs(),
): void {
  try {
    if (!existsSync(profilePath)) return;
    const cache = readCapabilityCache(profilePath);
    const entry = serviceEntry(cache, service);
    if (observation.account && (observation.account.email || observation.account.plan)) {
      entry.account = { ...observation.account, observedAt: now.toISOString() };
    }
    const available = new Set(observation.available ?? []);
    entry.capabilities = Object.fromEntries(
      Object.entries(entry.capabilities).filter(([capability]) => !available.has(capability)),
    );
    for (const notice of observation.unavailable ?? []) {
      // A retired feature mapped onto its successor is a fact about the
      // service, not about this account: nothing to route around or re-probe.
      if (notice.reason === 'superseded') continue;
      entry.capabilities[notice.capability] = {
        status: 'unavailable',
        reason: notice.reason,
        requested: notice.requested,
        ...(notice.used ? { used: notice.used } : {}),
        message: notice.message,
        observedAt: now.toISOString(),
        cooldownUntil: new Date(now.getTime() + cooldownSecs * 1000).toISOString(),
      };
    }
    writeCapabilityCache(profilePath, cache);
  } catch (error) {
    console.error(
      `[capability-cache] could not record observation for ${service}: ${
        error instanceof Error ? error.message : String(error)
      }`,
    );
  }
}

/**
 * Whether a capability is in cooldown on a profile at `now` (found missing,
 * and the cooldown has not expired). Selection uses this to route around the
 * profile; once it returns false the capability is worth probing again.
 */
export function isCapabilityInCooldown(
  cache: CapabilityCacheFile,
  service: string,
  capability: string,
  now: Date = new Date(),
): boolean {
  const record = cache.services[service]?.capabilities?.[capability];
  if (!record) return false;
  const until = Date.parse(record.cooldownUntil);
  return Number.isFinite(until) && until > now.getTime();
}

/**
 * The `model` string `ah ask` prints in its result header, extended with the
 * capability fallbacks, e.g. `Extra High (Pro unavailable: quota_exhausted)`.
 * `ah` releases that predate `notices` print only this field, so the fallback
 * is visible to them too.
 */
export function describeModelWithNotices(
  model: string | undefined,
  notices: CapabilityNotice[],
): string {
  const used = notices.find(n => n.used)?.used;
  const base = model ?? used ?? 'unknown';
  const what = notices.map(n => `${n.requested} unavailable: ${n.reason}`).join('; ');
  return `${base} (${what})`;
}
