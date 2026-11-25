/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The personal `ui.*` settings that are account preferences
 * (specs/Design-System/Themes.md THM-8, THM-8l): `ui.theme`, and `ui.motion`.
 *
 * The account holds the value (a field of `/api/v1/user/preferences`); each
 * device keeps a copy (`ah.ui.<name>`) that applies before the account
 * answers and holds where there is no account. This module is the rules
 * between the two, the same for every such setting, behind a service
 * interface so a test or a story can stand in for the hub:
 *
 * - at start, and when the page is shown again after a while, it reads the
 *   account: a value it knows wins over the device's copy (THM-8b), unless the
 *   device holds a change the account has not received (the pending mark),
 *   which is sent first (THM-8d); an account with no value is seeded from a
 *   choice this device saved (THM-8e);
 * - every choice is written to the account; the answer decides whether the
 *   pending mark stays (no answer: offline, a timeout, 5xx) or goes (a success,
 *   or "no account preferences here");
 * - nothing it does is ever an error the user sees (THM-8f).
 */

/**
 * The hub keeps no preferences for this viewer: not signed in, or a hub
 * without the endpoint (HTTP 401, 403, 404, 405, 501). The setting is then local
 * only (THM-8d).
 */
export class AccountPreferenceUnavailable extends Error {
  constructor(message = 'The account keeps no UI preferences here') {
    super(message);
    this.name = 'AccountPreferenceUnavailable';
  }
}

/** Reads and writes one `ui.*` preference of the account. */
export interface AccountPreferenceService<T extends string> {
  /**
   * The account's field as stored (`undefined` when unset). Throws
   * {@link AccountPreferenceUnavailable} when the hub keeps no preferences for
   * this viewer; any other rejection is a failure without an answer.
   */
  read(): Promise<string | undefined>;
  /** Writes `{ <field>: value }` and nothing else. Rejects as {@link read}. */
  write(value: T): Promise<void>;
}

/**
 * What the sync knows of the account's value:
 * - `unknown`: no answer yet (or the last read got none);
 * - `set`: the account holds a value this client knows;
 * - `unset`: the account holds none, or one this client does not know;
 * - `unavailable`: the hub keeps no preferences for this viewer.
 */
export type AccountPreferenceState = 'unknown' | 'set' | 'unset' | 'unavailable';

/** The device's copy (webui-shared ui-settings). */
export interface PreferenceDeviceStore<T extends string> {
  /** The choice this device saved, `null` if it never saved one. */
  saved(): T | null;
  save(value: T): void;
  pending(): boolean;
  setPending(pending: boolean): void;
}

export interface AccountPreferenceSyncOptions<T extends string> {
  service: AccountPreferenceService<T>;
  device: PreferenceDeviceStore<T>;
  /** A stored value as this release knows it; `undefined` for an unknown one. */
  parse: (raw: unknown) => T | undefined;
  /** Shows a value the account gave; the device's copy is already saved. */
  adopt: (value: T) => void;
  /** Told whenever what the sync knows of the account changes. */
  onAccountState?: (state: AccountPreferenceState) => void;
  /** A call that has not answered by then has no answer (THM-8c: 5 s). */
  timeoutMs?: number;
  /** How long a read stays fresh for {@link AccountPreferenceSync.refreshIfStale} (60 s). */
  refreshAfterMs?: number;
  now?: () => number;
}

export interface AccountPreferenceSync<T extends string> {
  /** Sends a pending choice, then reads the account (THM-8b, THM-8e). */
  sync(): Promise<AccountPreferenceState>;
  /**
   * The user chose `value`; the page shows it and the device saved it.
   * Writes it to the account (THM-8d). Resolves once the write has an answer.
   */
  choose(value: T): Promise<void>;
  /** Syncs when the last read is older than `refreshAfterMs` (THM-8c). */
  refreshIfStale(): Promise<void>;
  /** What the sync knows of the account's value. */
  accountState(): AccountPreferenceState;
}

type Outcome = 'ok' | 'unavailable' | 'failed';

export function createAccountPreferenceSync<T extends string>(
  options: AccountPreferenceSyncOptions<T>,
): AccountPreferenceSync<T> {
  const { service, device } = options;
  const timeoutMs = options.timeoutMs ?? 5000;
  const refreshAfterMs = options.refreshAfterMs ?? 60_000;
  const now = options.now ?? (() => Date.now());

  let state: AccountPreferenceState = 'unknown';
  let lastRead = Number.NEGATIVE_INFINITY;
  /** Bumped by every choice: a read that started before one must not undo it. */
  let generation = 0;
  /** Writes run one at a time, in order. */
  let writes: Promise<void> = Promise.resolve();
  let syncing: Promise<AccountPreferenceState> | undefined;

  const setState = (next: AccountPreferenceState) => {
    if (next === state) return;
    state = next;
    options.onAccountState?.(next);
  };

  function withTimeout<T>(call: () => Promise<T>): Promise<T> {
    return new Promise<T>((resolve, reject) => {
      const timer = setTimeout(() => reject(new Error('timed out')), timeoutMs);
      let started: Promise<T>;
      try {
        started = call();
      } catch (error) {
        clearTimeout(timer);
        reject(error);
        return;
      }
      started.then(
        value => {
          clearTimeout(timer);
          resolve(value);
        },
        (error: unknown) => {
          clearTimeout(timer);
          reject(error);
        },
      );
    });
  }

  const classify = (error: unknown): Outcome =>
    error instanceof AccountPreferenceUnavailable ? 'unavailable' : 'failed';

  /** Writes `setting`; settles the pending mark by the answer (THM-8d). */
  async function write(value: T): Promise<Outcome> {
    try {
      await withTimeout(() => service.write(value));
      device.setPending(false);
      setState('set');
      return 'ok';
    } catch (error) {
      const outcome = classify(error);
      if (outcome === 'unavailable') {
        device.setPending(false);
        setState('unavailable');
      }
      return outcome;
    }
  }

  async function runSync(): Promise<AccountPreferenceState> {
    // 1. A change the account has not received goes first (THM-8b, 2).
    if (device.pending()) {
      const mine = device.saved();
      if (mine !== null) {
        const outcome = await write(mine);
        if (outcome !== 'failed') lastRead = now();
        return state;
      }
      device.setPending(false);
    }

    // 2. Read the account.
    const startedAt = generation;
    let raw: string | undefined;
    try {
      raw = await withTimeout(() => service.read());
    } catch (error) {
      if (classify(error) === 'unavailable') {
        lastRead = now();
        setState('unavailable');
      }
      return state;
    }
    lastRead = now();

    const account = options.parse(raw);
    if (account !== undefined) {
      // 3. The account's value wins (unless the user chose while we read).
      if (startedAt === generation && device.saved() !== account) {
        device.save(account);
        options.adopt(account);
      }
      setState('set');
      return state;
    }

    if (raw !== undefined && raw !== null && raw !== '') {
      // A value a newer release added: never overwritten but by a choice.
      setState('unset');
      return state;
    }

    // 4. No value: seed it from this device's own choice, if it made one.
    const mine = device.saved();
    if (mine !== null && startedAt === generation) {
      device.setPending(true);
      const outcome = await write(mine);
      if (outcome === 'ok') return state;
      if (outcome === 'unavailable') return state;
    }
    setState('unset');
    return state;
  }

  const sync = (): Promise<AccountPreferenceState> => {
    if (!syncing) {
      syncing = writes.then(runSync).finally(() => {
        syncing = undefined;
      });
    }
    return syncing;
  };

  const choose = (value: T): Promise<void> => {
    generation += 1;
    // The hub said it keeps no preferences: local only until the next sync
    // (a load, a sign-in, the page shown again) asks again.
    if (state === 'unavailable') {
      device.setPending(false);
      return writes;
    }
    device.setPending(true);
    const mine = generation;
    const next = writes.then(async () => {
      // A later choice supersedes this one: only the last is sent.
      if (mine !== generation) return;
      await write(value);
    });
    writes = next.catch(() => undefined);
    return writes;
  };

  const refreshIfStale = async (): Promise<void> => {
    if (now() - lastRead < refreshAfterMs) return;
    await sync();
  };

  return { sync, choose, refreshIfStale, accountState: () => state };
}

/**
 * The `ui.*` settings that are account preferences, and the field of
 * `/api/v1/user/preferences` each is kept in (Themes.md THM-8l). The fields
 * of `ui.motion` and `ui.motionSpeed` are planned on the server
 * (specs/REST-Service/API.md § User Preferences); until a hub keeps them, they
 * read as unset and the settings stay local, as THM-8f prescribes.
 */
export const ACCOUNT_UI_PREFERENCE_FIELDS = {
  'ui.theme': 'theme',
  'ui.motion': 'motion',
  'ui.motionSpeed': 'motion_speed',
} as const;

export type AccountUiPreference = keyof typeof ACCOUNT_UI_PREFERENCE_FIELDS;

/** The REST client calls the live service makes. */
export interface UserPreferencesClient {
  getUserPreferences(): Promise<object>;
  updateUserPreferences(preferences: Record<string, string>): Promise<unknown>;
}

/** HTTP statuses that mean "no account preferences here" (THM-8d). */
const UNAVAILABLE_STATUSES = new Set([401, 403, 404, 405, 501]);

function rethrow(error: unknown): never {
  const status = (error as { status?: unknown } | null)?.status;
  if (typeof status === 'number' && UNAVAILABLE_STATUSES.has(status)) {
    throw new AccountPreferenceUnavailable();
  }
  throw error;
}

/**
 * The live service for one `ui.*` preference: its field of
 * `GET`/`PUT /api/v1/user/preferences` through the REST client.
 */
export function createLiveAccountPreferenceService<T extends string>(
  client: UserPreferencesClient,
  preference: AccountUiPreference,
): AccountPreferenceService<T> {
  const field = ACCOUNT_UI_PREFERENCE_FIELDS[preference];
  return {
    read: async () => {
      try {
        const preferences = (await client.getUserPreferences()) as Record<string, unknown>;
        const value = preferences?.[field];
        return typeof value === 'string' ? value : undefined;
      } catch (error) {
        return rethrow(error);
      }
    },
    write: async value => {
      try {
        await client.updateUserPreferences({ [field]: value });
      } catch (error) {
        rethrow(error);
      }
    },
  };
}
