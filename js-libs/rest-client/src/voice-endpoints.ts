/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * Voice endpoints as a trusted device sees them: the pairings waiting on the
 * hub and the registry of paired endpoints (specs/Voice-Apps.md § Pairing and
 * signed requests, step 4 and "Unpairing"; specs/REST-Service/API.md § Voice
 * endpoints).
 *
 * The wire types mirror `crates/ah-rest-server/src/handlers/voice_endpoints.rs`
 * (camelCase fields). The routes are methods of `ApiClient`; this module holds
 * what they exchange and the checked reading of the hub's answers. The hub
 * never returns a pairing's code: the person reads it from the device and
 * types it.
 */

import { readVoiceSurfaceCapabilities, type VoiceSurfaceCapabilities } from './voice-rings.js';

/** A pairing waiting on the hub (`GET /api/v1/voice/endpoints/pairings`). */
export interface VoiceEndpointPairing {
  pairingId: string;
  deviceName: string;
  /** What the endpoint declared it has (screen, microphone, speaker, ...). */
  surface: VoiceSurfaceCapabilities;
  /** RFC 3339: when the pairing expires unconfirmed. */
  expiresAt: string;
}

/** A paired endpoint, as the registry lists it (`GET /api/v1/voice/endpoints`). */
export interface VoiceEndpoint {
  endpointId: string;
  deviceName: string;
  room: string;
  surface: VoiceSurfaceCapabilities;
  /** RFC 3339: when it was paired. */
  pairedAt: string;
  /** RFC 3339: when it was last seen, or null if never since pairing. */
  lastSeenAt: string | null;
}

/**
 * The answer to a typed code (`POST /api/v1/voice/endpoints/pairings/{pairingId}/confirm`).
 * A wrong code, and a pairing that ended meanwhile, are answers the screen
 * shows, not failures:
 *
 * - `paired`: the code matched; the endpoint as the registry now lists it.
 * - `wrong_code`: the code did not match (`422`); `cancelled` once it was the
 *   third, which cancels the pairing.
 * - `ended`: the pairing expired or was cancelled (`410`), is not known to
 *   the hub (`404`), was already decided (`409`), or its key was paired
 *   meanwhile through another pairing (`409`). The device must ask again.
 *
 * Any other refusal (a room the hub refuses, a hub that does not serve the
 * routes) rejects with `ApiClientError`.
 */
export type VoiceEndpointConfirm =
  | { outcome: 'paired'; endpoint: VoiceEndpoint }
  | { outcome: 'wrong_code'; cancelled: boolean }
  | { outcome: 'ended'; status: 404 | 409 | 410 };

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value);
}

function readPairing(value: unknown): VoiceEndpointPairing | null {
  if (!isRecord(value)) return null;
  const { pairingId, deviceName, surface, expiresAt } = value;
  if (
    typeof pairingId !== 'string' ||
    typeof deviceName !== 'string' ||
    typeof expiresAt !== 'string'
  ) {
    return null;
  }
  return { pairingId, deviceName, surface: readVoiceSurfaceCapabilities(surface), expiresAt };
}

/** Reads one registry entry; null when a required field is missing. */
export function readVoiceEndpoint(value: unknown): VoiceEndpoint | null {
  if (!isRecord(value)) return null;
  const { endpointId, deviceName, room, surface, pairedAt, lastSeenAt } = value;
  if (
    typeof endpointId !== 'string' ||
    typeof deviceName !== 'string' ||
    typeof room !== 'string' ||
    typeof pairedAt !== 'string'
  ) {
    return null;
  }
  return {
    endpointId,
    deviceName,
    room,
    surface: readVoiceSurfaceCapabilities(surface),
    pairedAt,
    lastSeenAt: typeof lastSeenAt === 'string' ? lastSeenAt : null,
  };
}

/** Reads the list `GET /api/v1/voice/endpoints/pairings` returns, dropping malformed pairings. */
export function readVoiceEndpointPairings(body: unknown): VoiceEndpointPairing[] {
  if (!isRecord(body) || !Array.isArray(body['pairings'])) return [];
  return body['pairings'].flatMap(value => {
    const pairing = readPairing(value);
    return pairing ? [pairing] : [];
  });
}

/** Reads the registry `GET /api/v1/voice/endpoints` returns, dropping malformed entries. */
export function readVoiceEndpoints(body: unknown): VoiceEndpoint[] {
  if (!isRecord(body) || !Array.isArray(body['endpoints'])) return [];
  return body['endpoints'].flatMap(value => {
    const endpoint = readVoiceEndpoint(value);
    return endpoint ? [endpoint] : [];
  });
}

/** Reads `{ "endpoint": {...} }`, the answer to a confirm or a room change; null when malformed. */
export function readVoiceEndpointAnswer(body: unknown): VoiceEndpoint | null {
  return isRecord(body) ? readVoiceEndpoint(body['endpoint']) : null;
}

/**
 * Whether a refused confirm is a wrong code, and if so whether it cancelled
 * the pairing: the hub answers `422` with `{ "error": "wrong code",
 * "cancelled": <bool> }`. Any other `422` (a malformed room) is not.
 */
export function readWrongCode(status: number, body: unknown): { cancelled: boolean } | null {
  if (status !== 422 || !isRecord(body) || body['error'] !== 'wrong code') return null;
  return { cancelled: body['cancelled'] === true };
}
