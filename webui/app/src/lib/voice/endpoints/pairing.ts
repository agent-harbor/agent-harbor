/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The trusted device's side of voice-endpoint pairing
 * (specs/Voice-Apps.md § Pairing and signed requests, step 4 and
 * "Unpairing"): the pairings waiting on the hub, the typed code that pairs
 * one, and the registry of paired endpoints with their rooms.
 *
 * - The waiting list is read now and again every {@link PAIRING_POLL_MS}
 *   while the screen is open, one read at a time, so a device that has just
 *   asked appears without a reload. A hub that does not serve the routes
 *   (a hosted hub answers `404`) stops the reads and hides the screen.
 * - A code is sent only when it is six digits once whitespace is removed, as
 *   the hub compares it: a typo of the wrong length would otherwise use up one
 *   of the three tries.
 * - A wrong code is said on its row; the third cancels the pairing, which
 *   then leaves the list with that reason. A pairing that expired or was
 *   decided meanwhile leaves the list too, saying the device must ask again.
 * - The hub never returns a code; nothing here holds one beyond the typed
 *   text the caller passes in.
 *
 * The routes are `ApiClient` methods (js-libs/rest-client/src/voice-endpoints.ts);
 * the services interface lets tests drive this without a hub or real timers.
 */

import { createSignal, type Accessor } from 'solid-js';

import type {
  VoiceEndpoint,
  VoiceEndpointConfirm,
  VoiceEndpointPairing,
} from '@agent-harbor/rest-client';

/** How often the waiting list is read while the screen is open. */
export const PAIRING_POLL_MS = 5_000;

/** The digits of a pairing code (Voice-Apps.md, step 3). */
export const CODE_DIGITS = 6;

/** The longest room name the hub accepts, in characters. */
export const MAX_ROOM_CHARS = 64;

/** What the screen needs: the hub's routes, and a timer the tests can drive. */
export interface PairingServices {
  listPairings(): Promise<VoiceEndpointPairing[]>;
  listEndpoints(): Promise<VoiceEndpoint[]>;
  confirm(pairingId: string, code: string, room: string): Promise<VoiceEndpointConfirm>;
  cancel(pairingId: string): Promise<void>;
  setRoom(endpointId: string, room: string): Promise<VoiceEndpoint>;
  unpair(endpointId: string): Promise<void>;
  /** Whether a failed read means the hub does not serve the routes here. */
  isNotServed(error: unknown): boolean;
  setTimer(run: () => void, ms: number): unknown;
  clearTimer(handle: unknown): void;
}

/** What a row says after its last action. */
export type PairingNotice =
  | { kind: 'code_format' }
  | { kind: 'room_format' }
  | { kind: 'wrong_code' }
  | { kind: 'failed' };

/** A pairing that left the list, and why: shown until dismissed. */
export interface ClosedPairing {
  pairing: VoiceEndpointPairing;
  reason: 'paired' | 'three_wrong_codes' | 'ended' | 'cancelled';
}

export type Served = 'unknown' | 'served' | 'not_served';

export interface PairingVM {
  served: Accessor<Served>;
  pairings: Accessor<VoiceEndpointPairing[]>;
  endpoints: Accessor<VoiceEndpoint[]>;
  /** The rooms already used, sorted, for the room field's suggestions. */
  rooms: Accessor<string[]>;
  closed: Accessor<ClosedPairing[]>;
  notice(pairingId: string): PairingNotice | undefined;
  /** An action on this pairing or endpoint is in flight. */
  busy(id: string): boolean;
  /** Reads both lists now, then the waiting list every {@link PAIRING_POLL_MS}. */
  start(): void;
  stop(): void;
  /** Reads both lists once. */
  refresh(): Promise<void>;
  confirm(pairingId: string, code: string, room: string): Promise<void>;
  cancel(pairingId: string): Promise<void>;
  setRoom(endpointId: string, room: string): Promise<boolean>;
  unpair(endpointId: string): Promise<boolean>;
  dismissClosed(pairingId: string): void;
}

/** `map` without the entry of `id`. */
function without<T>(map: Record<string, T>, id: string): Record<string, T> {
  return Object.fromEntries(Object.entries(map).filter(([key]) => key !== id));
}

/** The typed code as the hub compares it, or null when it is not six digits. */
export function normalizedCode(typed: string): string | null {
  const code = typed.replace(/\s+/g, '');
  return new RegExp(`^[0-9]{${CODE_DIGITS}}$`).test(code) ? code : null;
}

/** The room as the hub keeps it, or null when the hub would refuse it. */
export function normalizedRoom(typed: string): string | null {
  const room = typed.trim();
  if (!room || [...room].length > MAX_ROOM_CHARS) return null;
  // Control characters, quotes and backslashes are refused by the hub.
  // eslint-disable-next-line no-control-regex
  if (/[\u0000-\u001f\u007f-\u009f"\\]/.test(room)) return null;
  return room;
}

/** Whole minutes left before `expiresAt`, rounded up; 0 once it has passed. */
export function minutesLeft(expiresAt: string, now: number): number {
  const left = Date.parse(expiresAt) - now;
  return Number.isFinite(left) && left > 0 ? Math.ceil(left / 60_000) : 0;
}

export function createPairingVM(services: PairingServices): PairingVM {
  const [served, setServed] = createSignal<Served>('unknown');
  const [pairings, setPairings] = createSignal<VoiceEndpointPairing[]>([]);
  const [endpoints, setEndpoints] = createSignal<VoiceEndpoint[]>([]);
  const [closed, setClosed] = createSignal<ClosedPairing[]>([]);
  const [notices, setNotices] = createSignal<Record<string, PairingNotice>>({});
  const [inFlight, setInFlight] = createSignal<ReadonlySet<string>>(new Set());

  let running = false;
  let reading = false;
  let timer: unknown;
  // Pairings decided here (paired, cancelled, or cancelled by the third wrong
  // code). A read that started before the decision may still list one; it is
  // never put back, nor closed again as ended.
  const decided = new Set<string>();

  const setNotice = (id: string, notice: PairingNotice | undefined) =>
    setNotices(current => (notice ? { ...current, [id]: notice } : without(current, id)));
  const withBusy = async <T>(id: string, run: () => Promise<T>): Promise<T> => {
    setInFlight(current => new Set(current).add(id));
    try {
      return await run();
    } finally {
      setInFlight(current => {
        const next = new Set(current);
        next.delete(id);
        return next;
      });
    }
  };
  const close = (pairing: VoiceEndpointPairing, reason: ClosedPairing['reason']) => {
    if (reason !== 'ended') decided.add(pairing.pairingId);
    setPairings(current => current.filter(p => p.pairingId !== pairing.pairingId));
    setNotice(pairing.pairingId, undefined);
    setClosed(current => [
      ...current.filter(c => c.pairing.pairingId !== pairing.pairingId),
      { pairing, reason },
    ]);
  };
  const notServed = () => {
    setServed('not_served');
    stop();
  };

  async function readPairings(): Promise<void> {
    if (reading) return;
    reading = true;
    try {
      const listed = (await services.listPairings()).filter(p => !decided.has(p.pairingId));
      setServed('served');
      // A pairing that left the list since the last read, other than by an
      // action here, expired or was decided elsewhere.
      const still = new Set(listed.map(p => p.pairingId));
      for (const gone of pairings().filter(p => !still.has(p.pairingId))) close(gone, 'ended');
      setPairings(listed);
    } catch (error) {
      if (services.isNotServed(error)) notServed();
      // Any other failed read keeps the list as it was; the next read retries.
    } finally {
      reading = false;
    }
  }

  async function readEndpoints(): Promise<void> {
    try {
      setEndpoints(await services.listEndpoints());
    } catch (error) {
      if (services.isNotServed(error)) notServed();
    }
  }

  function schedule() {
    if (!running) return;
    timer = services.setTimer(() => {
      void readPairings().finally(schedule);
    }, PAIRING_POLL_MS);
  }

  function stop() {
    running = false;
    if (timer !== undefined) services.clearTimer(timer);
    timer = undefined;
  }

  const pairingById = (id: string) => pairings().find(p => p.pairingId === id);

  return {
    served,
    pairings,
    endpoints,
    rooms: () => [...new Set(endpoints().map(e => e.room))].sort((a, b) => a.localeCompare(b)),
    closed,
    notice: id => notices()[id],
    busy: id => inFlight().has(id),
    start() {
      if (running) return;
      running = true;
      void Promise.all([readPairings(), readEndpoints()]).finally(schedule);
    },
    stop,
    async refresh() {
      await Promise.all([readPairings(), readEndpoints()]);
    },
    async confirm(pairingId, typedCode, typedRoom) {
      const pairing = pairingById(pairingId);
      if (!pairing || inFlight().has(pairingId)) return;
      const code = normalizedCode(typedCode);
      if (!code) {
        setNotice(pairingId, { kind: 'code_format' });
        return;
      }
      const room = normalizedRoom(typedRoom);
      if (!room) {
        setNotice(pairingId, { kind: 'room_format' });
        return;
      }
      await withBusy(pairingId, async () => {
        let answer: VoiceEndpointConfirm;
        try {
          answer = await services.confirm(pairingId, code, room);
        } catch {
          setNotice(pairingId, { kind: 'failed' });
          return;
        }
        if (answer.outcome === 'paired') {
          const paired = answer.endpoint;
          close(pairing, 'paired');
          setEndpoints(current => [
            ...current.filter(e => e.endpointId !== paired.endpointId),
            paired,
          ]);
        } else if (answer.outcome === 'wrong_code') {
          if (answer.cancelled) close(pairing, 'three_wrong_codes');
          else setNotice(pairingId, { kind: 'wrong_code' });
        } else {
          close(pairing, 'ended');
        }
      });
    },
    async cancel(pairingId) {
      const pairing = pairingById(pairingId);
      if (!pairing || inFlight().has(pairingId)) return;
      await withBusy(pairingId, async () => {
        try {
          await services.cancel(pairingId);
          close(pairing, 'cancelled');
        } catch {
          // Already ended: the next read takes it off the list with that reason.
          setNotice(pairingId, { kind: 'failed' });
        }
      });
    },
    async setRoom(endpointId, typedRoom) {
      const room = normalizedRoom(typedRoom);
      if (!room || inFlight().has(endpointId)) return false;
      return withBusy(endpointId, async () => {
        try {
          const updated = await services.setRoom(endpointId, room);
          setEndpoints(current => current.map(e => (e.endpointId === endpointId ? updated : e)));
          return true;
        } catch {
          return false;
        }
      });
    },
    async unpair(endpointId) {
      if (inFlight().has(endpointId)) return false;
      return withBusy(endpointId, async () => {
        try {
          await services.unpair(endpointId);
          setEndpoints(current => current.filter(e => e.endpointId !== endpointId));
          return true;
        } catch {
          return false;
        }
      });
    },
    dismissClosed(pairingId) {
      setClosed(current => current.filter(c => c.pairing.pairingId !== pairingId));
    },
  };
}
