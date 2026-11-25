/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The Settings page's stand-in services (WTA-AREQ10): preferences kept in
 * memory, no configured speech engines and no voice service (a call or a
 * preview says so), the installed Extras, and each scope's Extras defaults,
 * which the editors add to and remove from. The microphone is unavailable,
 * and the assistant's audio plays nothing.
 */

import type {
  CapabilityPolicy,
  ExtraDefaultsResponse,
  ExtraOptionsScope,
  ExtrasListResponse,
  UserPreferences,
} from '@agent-harbor/rest-client';

import { VoiceCaptureUnavailableError } from '../lib/voice/audio-capture';
import type { SettingsApi, SettingsServices } from '../pages/settings/services';

/** A rich `org` scope: a healthy enabled Extra with an option override, and a
 * disabled Extra (EX16) whose admin removal left a pinned remediation card. */
export const ORG_EXTRA_DEFAULTS: ExtraDefaultsResponse = {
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
      disabledReason: 'The Figma Extra was removed from the offered catalog by an admin.',
      remediation:
        'Ask an org admin to re-add `figma-wireframing` to the marketplace, then re-enable it here.',
    },
  ],
  effective: [
    { name: 'spec-review', title: 'Spec Review', state: 'enabled' },
    { name: 'repo-guard', title: 'Repo Guard', state: 'enabled' },
  ],
};

/** A leaf `repo` scope with a single healthy enabled Extra. */
export const REPO_EXTRA_DEFAULTS: ExtraDefaultsResponse = {
  scope: 'repo',
  enabled: [{ name: 'repo-guard', title: 'Repo Guard', state: 'enabled' }],
  effective: [{ name: 'repo-guard', title: 'Repo Guard', state: 'enabled' }],
};

export type ScopeExtraDefaults = Partial<Record<ExtraOptionsScope, ExtraDefaultsResponse>>;

export const STAND_IN_EXTRA_DEFAULTS: ScopeExtraDefaults = {
  org: ORG_EXTRA_DEFAULTS,
  repo: REPO_EXTRA_DEFAULTS,
};

export interface StandInSettingsOptions {
  /** Each scope's Extras defaults; unlisted scopes are empty. Default: {@link STAND_IN_EXTRA_DEFAULTS}. */
  extraDefaults?: ScopeExtraDefaults;
  /** The installed Extras and the layered default set. */
  extras?: ExtrasListResponse;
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
  const defaults: ScopeExtraDefaults = structuredClone(
    options.extraDefaults ?? STAND_IN_EXTRA_DEFAULTS,
  );
  let extras: ExtrasListResponse = structuredClone(
    options.extras ?? { default: ['spec-review'], installed: ['spec-review', 'repo-guard'] },
  );
  let preferences: UserPreferences = { ...options.preferences };
  const readScope = (scope: ExtraOptionsScope): ExtraDefaultsResponse =>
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
    listExtras: async () => extras,
    addExtra: async ({ name }) => {
      extras = { ...extras, installed: [...new Set([...extras.installed, name])] };
      return { scope: 'user', reference: name, default: extras.default };
    },
    removeExtra: async name => {
      extras = {
        default: extras.default.filter(n => n !== name),
        installed: extras.installed.filter(n => n !== name),
      };
      return { scope: 'user', reference: name, default: extras.default };
    },
    getExtraDefaults: async scope => readScope(scope),
    setExtraDefaults: async request => {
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
  return {
    api: createStandInSettingsApi(options),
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
