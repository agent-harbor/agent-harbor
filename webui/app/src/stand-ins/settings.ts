/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The Settings page's stand-in services (WTA-AREQ10): preferences kept in
 * memory, no configured speech engines and no voice service (a call or a
 * preview says so), the installed Extensions, and each scope's Extensions defaults,
 * which the editors add to and remove from. The microphone is unavailable,
 * and the assistant's audio plays nothing.
 */

import type {
  CapabilityPolicy,
  ExtensionDefaultsResponse,
  ExtensionOptionsScope,
  ExtensionsListResponse,
  UserPreferences,
} from '@agent-harbor/rest-client';

import type { TelemetryBadgeConfigResponse } from '@agent-harbor/webui-shared/services/telemetry-badge-client';
import type {
  OtelStatusResponse,
  OtelTestExportResponse,
} from '@agent-harbor/webui-shared/services/telemetry-health-client';
import { enabledBadgeFixture } from '@agent-harbor/webui-shared/viewmodel/__fixtures__/telemetry-badge';
import {
  FIXTURE_NOW_MS,
  telemetryStatusFixture,
  testExportSuccessFixture,
} from '@agent-harbor/webui-shared/viewmodel/__fixtures__/telemetry-health';

import type { BadgeClipboard } from '../components/telemetry/TelemetryBadgeSettings';
import { VoiceCaptureUnavailableError } from '../lib/voice/audio-capture';
import type { SettingsApi, SettingsServices } from '../pages/settings/services';

/** A rich `org` scope: a healthy enabled Extension with an option override, and a
 * disabled Extension (EX16) whose admin removal left a pinned remediation card. */
export const ORG_EXTRA_DEFAULTS: ExtensionDefaultsResponse = {
  scope: 'org',
  enabled: [
    {
      name: 'spec-review',
      title: 'Spec Review',
      state: 'enabled',
      affectsSessions: true,
      options: { threshold: '0.3' },
    },
    {
      name: 'figma-wireframing',
      title: 'Figma Wireframing',
      state: 'disabled',
      affectsSessions: true,
      disabledReason: 'The Figma Extension was removed from the offered catalog by an admin.',
      remediation:
        'Ask an org admin to re-add `figma-wireframing` to the marketplace, then re-enable it here.',
    },
  ],
  effective: [
    { name: 'spec-review', title: 'Spec Review', state: 'enabled' },
    { name: 'repo-guard', title: 'Repo Guard', state: 'enabled' },
  ],
};

/** A leaf `repo` scope with a single healthy enabled Extension. */
export const REPO_EXTRA_DEFAULTS: ExtensionDefaultsResponse = {
  scope: 'repo',
  enabled: [{ name: 'repo-guard', title: 'Repo Guard', state: 'enabled' }],
  effective: [{ name: 'repo-guard', title: 'Repo Guard', state: 'enabled' }],
};

export type ScopeExtensionDefaults = Partial<
  Record<ExtensionOptionsScope, ExtensionDefaultsResponse>
>;

export const STAND_IN_EXTENSION_DEFAULTS: ScopeExtensionDefaults = {
  org: ORG_EXTRA_DEFAULTS,
  repo: REPO_EXTRA_DEFAULTS,
};

/** A server's refusal, as the REST client rejects: its HTTP status and detail. */
export interface StandInHttpFailure {
  status: number;
  detail?: string;
}

/** An answer the stand-in gives: a value, a refusal, or none yet (`pending`). */
export type StandInAnswer<T> = T | StandInHttpFailure | 'pending';

function answer<T>(value: StandInAnswer<T>): Promise<T> {
  if (value === 'pending') return new Promise<T>(() => undefined);
  if (typeof value === 'object' && value !== null && 'status' in value && !('ok' in value)) {
    const failure = value as StandInHttpFailure;
    const error = Object.assign(new Error(failure.detail ?? `HTTP ${failure.status}`), {
      status: failure.status,
      ...(failure.detail ? { apiError: { detail: failure.detail } } : {}),
    });
    return Promise.reject(error);
  }
  return Promise.resolve(value as T);
}

/**
 * The telemetry fixture's processes moved to now, so a story shows them as the
 * fixture means them (reporting, or stale) whatever day it is drawn on.
 */
export function telemetryStatusNow(status: OtelStatusResponse = telemetryStatusFixture()) {
  const shift = Date.now() - FIXTURE_NOW_MS;
  return {
    ...status,
    processes: status.processes.map(process => ({
      ...process,
      startedAtUnixMs: process.startedAtUnixMs + shift,
      updatedAtUnixMs: process.updatedAtUnixMs + shift,
    })),
  };
}

/** The telemetry fixture with nothing dropped and every process reporting. */
export function healthyTelemetryStatus(): OtelStatusResponse {
  const status = telemetryStatusNow();
  const processes = status.processes.map(process => ({
    ...process,
    state: 'active' as const,
    updatedAtUnixMs: Date.now() - 2_000,
    droppedItems: 0,
    dropped: [],
  }));
  return {
    ...status,
    processes,
    totals: { ...status.totals, activeExporters: processes.length, droppedItems: 0 },
  };
}

export interface StandInSettingsOptions {
  /** The Telemetry tab's status read (default: {@link healthyTelemetryStatus}). */
  telemetryStatus?: StandInAnswer<OtelStatusResponse>;
  /** The Telemetry tab's self-test (default: a passing export). */
  telemetryTestExport?: StandInAnswer<OtelTestExportResponse>;
  /** The Public Badge tab's stored settings (default: an enabled badge). */
  badgeConfig?: StandInAnswer<TelemetryBadgeConfigResponse>;
  /** The badge save's answer (default: the saved settings). */
  badgeSave?: StandInHttpFailure;
  /** The snippet's clipboard: `refuses` rejects every write; default: one that accepts. */
  clipboard?: 'accepts' | 'refuses';
  /** Each scope's Extensions defaults; unlisted scopes are empty. Default: {@link STAND_IN_EXTENSION_DEFAULTS}. */
  extensionDefaults?: ScopeExtensionDefaults;
  /** The installed Extensions and the layered default set. */
  extensions?: ExtensionsListResponse;
  /** The Extensions list read refused (the Extensions tab's error). */
  extensionsError?: StandInHttpFailure;
  preferences?: UserPreferences;
}

const noVoiceService = () => Promise.reject(new Error('The stand-in has no voice service.'));
const noPolicyService = () =>
  Promise.reject(new Error('The stand-in has no capability-policy service.'));

/** An empty `standard` policy of `scope`, as a server that never wrote one serves it. */
const emptyPolicy = (scope: 'org' | 'workspace'): CapabilityPolicy => ({
  scope,
  inherited: false,
  revision: 0,
  ceiling: [],
  defaults: [],
  profiles: {},
  templates: {},
  preset: 'standard',
  effects: {},
  cap: {},
  audit: [],
});

export function createStandInSettingsApi(options: StandInSettingsOptions = {}): SettingsApi {
  // Cloned, so a story's edits do not leak into the shared fixtures.
  const defaults: ScopeExtensionDefaults = structuredClone(
    options.extensionDefaults ?? STAND_IN_EXTENSION_DEFAULTS,
  );
  let extensions: ExtensionsListResponse = structuredClone(
    options.extensions ?? { default: ['spec-review'], installed: ['spec-review', 'repo-guard'] },
  );
  let preferences: UserPreferences = { ...options.preferences };
  const readScope = (scope: ExtensionOptionsScope): ExtensionDefaultsResponse =>
    defaults[scope] ?? { scope, enabled: [] };

  const api: SettingsApi = {
    getUserPreferences: async () => preferences,
    updateUserPreferences: async prefs => (preferences = { ...preferences, ...prefs }),
    getVoiceTtsBackends: async () => ({
      configSource: 'stand-in',
      defaultTtsEngineId: null,
      engines: [],
    }),
    previewVoiceTts: noVoiceService,
    startVoiceCall: noVoiceService,
    pushVoiceCallChunk: noVoiceService,
    finalizeVoiceCall: noVoiceService,
    listExtensions: () =>
      options.extensionsError
        ? answer<ExtensionsListResponse>(options.extensionsError)
        : Promise.resolve(extensions),
    addExtra: async ({ name }) => {
      extensions = { ...extensions, installed: [...new Set([...extensions.installed, name])] };
      return { scope: 'user', reference: name, default: extensions.default };
    },
    removeExtra: async name => {
      extensions = {
        default: extensions.default.filter(n => n !== name),
        installed: extensions.installed.filter(n => n !== name),
      };
      return { scope: 'user', reference: name, default: extensions.default };
    },
    getExtensionDefaults: async scope => readScope(scope),
    setExtensionDefaults: async request => {
      const scope = request.scope;
      const current = readScope(scope);
      const enabled = current.enabled.filter(e => !(request.remove ?? []).includes(e.name));
      for (const entry of request.add ?? []) {
        enabled.push({
          name: entry.name,
          title: entry.name,
          state: 'enabled',
          affectsSessions: true,
          ...(entry.options ? { options: entry.options } : {}),
        });
      }
      defaults[scope] = { ...current, scope, enabled };
      return defaults[scope]!;
    },
    // The capability policy (Settings → Capability policy): an empty policy
    // and no registry; a change, its preview and pending settlements say the
    // stand-in has no service for them.
    getCapabilityPolicy: async () => [emptyPolicy('org'), emptyPolicy('workspace')],
    listCapabilities: async () => [],
    listPolicyPresets: async () => [],
    previewCapabilityPolicy: noPolicyService,
    patchCapabilityPolicy: noPolicyService,
    listPendingSettlements: noPolicyService,
    settlePendingRequests: noPolicyService,
  };
  return api;
}

export function createStandInSettingsServices(
  options: StandInSettingsOptions = {},
): SettingsServices {
  let badge = options.badgeConfig ?? enabledBadgeFixture();
  const clipboard: BadgeClipboard = {
    writeText: async () => {
      if (options.clipboard === 'refuses') throw new Error('The clipboard refused the write.');
    },
  };
  return {
    api: createStandInSettingsApi(options),
    telemetryHealth: {
      getStatus: () => answer(options.telemetryStatus ?? healthyTelemetryStatus()),
      runTestExport: () => answer(options.telemetryTestExport ?? testExportSuccessFixture()),
    },
    telemetryBadge: {
      getConfig: () => answer(badge),
      putConfig: async config => {
        if (options.badgeSave) return answer<TelemetryBadgeConfigResponse>(options.badgeSave);
        const current = await answer(badge);
        badge = { ...current, ...config };
        return badge;
      },
    },
    clipboard,
    // A hub with no Web Push key: the Notifications tab says it is not set up.
    push: {
      api: {
        vapidKey: async () => null,
        register: async () => 'stand-in',
        list: async () => [],
        remove: async () => undefined,
        test: async () => 'accepted',
      },
      browser: {
        supported: () => true,
        permission: () => 'default',
        requestPermission: async () => 'default',
        subscription: async () => null,
        subscribe: () => Promise.reject(new Error('The stand-in has no push service.')),
        unsubscribe: async () => undefined,
      },
      deviceId: () => 'stand-in-device',
      platform: 'web',
    },
    voice: {
      startCapture: () =>
        Promise.reject(new VoiceCaptureUnavailableError('The stand-in has no microphone.')),
      createPlayback: () => ({
        play: async () => false,
        playAudio: async () => false,
        stop: () => undefined,
        dispose: () => undefined,
      }),
    },
  };
}
