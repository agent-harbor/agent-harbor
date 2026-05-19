/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { describe, expect, it, vi } from 'vitest';
import { ApiClient } from '../src/client.js';

describe('persistent voice-call client methods', () => {
  it('gets manager voice MCP-style descriptors from the REST metadata endpoint', async () => {
    const descriptors = {
      schemaVersion: 'manager-voice-descriptors.v1',
      transport: 'rest',
      resources: [
        {
          id: 'manager.context_snapshot',
          name: 'Manager Context Snapshot',
          uriTemplate: 'ah://manager/context-snapshot{?source,workspaceId}',
          description: 'Policy-filtered manager context snapshot.',
          source: 'rest',
          consentRequired: false,
        },
      ],
      prompts: [
        {
          id: 'manager.voice.live_responder',
          name: 'Live Manager Voice Responder',
          description: 'Template for brief spoken replies.',
          arguments: ['callId', 'contextResourceUris'],
          userControlled: true,
        },
      ],
      tools: [
        {
          id: 'manager.intervention.pause_task',
          name: 'Pause Task Via Consented Intervention',
          method: 'POST',
          path: '/api/v1/manager/thinking-assistants/{assistantId}/interventions',
          description: 'Apply a consented pauseTask intervention.',
          readOnly: false,
          mutating: true,
          consentRequired: true,
          resourceUriScopes: ['ah://tasks/{taskId}'],
        },
      ],
    };
    const fetchMock = vi.fn(async () => {
      return new Response(JSON.stringify(descriptors), {
        status: 200,
        headers: { 'Content-Type': 'application/json' },
      });
    });
    const client = new ApiClient({
      baseUrl: 'http://localhost:8080/api/v1',
      fetch: fetchMock as typeof fetch,
    });

    await expect(client.getManagerVoiceDescriptors()).resolves.toEqual(descriptors);
    expect(fetchMock).toHaveBeenCalledWith(
      'http://localhost:8080/api/v1/manager/voice-descriptors',
      expect.objectContaining({
        headers: expect.objectContaining({
          'Content-Type': 'application/json',
        }),
      }),
    );
  });

  it('posts selected TTS preview options to the preview endpoint', async () => {
    const previewResponse = {
      audioBase64: 'UklGRg==',
      contentType: 'audio/wav',
      backendId: 'fixture-tts',
      voiceId: 'fixture-voice',
      audioBytes: 44,
      sampleRateHz: 16000,
      durationMs: 250,
      audioBlake3: 'preview-hash',
      text: 'Agent Harbor voice preview is ready.',
      adapted: true,
    };
    const fetchMock = vi.fn(async () => {
      return new Response(JSON.stringify(previewResponse), {
        status: 200,
        headers: { 'Content-Type': 'application/json' },
      });
    });
    const client = new ApiClient({
      baseUrl: 'http://localhost:8080/api/v1',
      fetch: fetchMock as typeof fetch,
    });

    await expect(
      client.previewVoiceTts({
        backendId: 'fixture-tts',
        voiceId: 'fixture-voice',
        text: 'Preview this.',
        sampleRateHz: 16000,
        applyContentAdaptation: false,
      }),
    ).resolves.toEqual(previewResponse);

    expect(fetchMock).toHaveBeenCalledWith(
      'http://localhost:8080/api/v1/voice/tts/preview',
      expect.objectContaining({
        method: 'POST',
        headers: expect.objectContaining({
          'Content-Type': 'application/json',
        }),
        body: JSON.stringify({
          backendId: 'fixture-tts',
          voiceId: 'fixture-voice',
          text: 'Preview this.',
          sampleRateHz: 16000,
          applyContentAdaptation: false,
        }),
      }),
    );
  });

  it('starts a persistent voice call with camelCase preferences and source context', async () => {
    const startResponse = {
      callId: 'call-123',
      source: 'alwaysOn',
      nextSequence: 0,
      completedTurns: 0,
      closed: false,
      terminalReason: null,
      idleTimeoutMs: 30000,
      maxDurationMs: 600000,
      maxAudioBytes: 10485760,
    };
    const fetchMock = vi.fn(async () => {
      return new Response(JSON.stringify(startResponse), {
        status: 200,
        headers: { 'Content-Type': 'application/json' },
      });
    });
    const client = new ApiClient({
      baseUrl: 'http://localhost:8080/api/v1',
      fetch: fetchMock as typeof fetch,
    });

    const response = await client.startVoiceCall({
      source: 'alwaysOn',
      ttsVoice: 'fixture-voice',
      leader: 'Harbor',
      leaderSuffix: 'please',
      requireLeaderOnFirstTurn: true,
      webUi: { route: '/settings' },
      sourceContext: [
        {
          key: 'webui.route',
          source: 'webUi',
          summary: 'Settings voice tab',
          resourceUri: 'ah://webui/settings',
          requiresScreenOrChannelConsent: false,
        },
      ],
    });

    expect(response).toEqual(startResponse);
    expect(fetchMock).toHaveBeenCalledWith(
      'http://localhost:8080/api/v1/voice/calls',
      expect.objectContaining({
        method: 'POST',
        headers: expect.objectContaining({
          'Content-Type': 'application/json',
        }),
        body: JSON.stringify({
          source: 'alwaysOn',
          ttsVoice: 'fixture-voice',
          leader: 'Harbor',
          leaderSuffix: 'please',
          requireLeaderOnFirstTurn: true,
          webUi: { route: '/settings' },
          sourceContext: [
            {
              key: 'webui.route',
              source: 'webUi',
              summary: 'Settings voice tab',
              resourceUri: 'ah://webui/settings',
              requiresScreenOrChannelConsent: false,
            },
          ],
        }),
      }),
    );
  });

  it('pushes JSON WAV chunks, reconnects, and finalizes a persistent voice call', async () => {
    const responses = [
      {
        callId: 'call-123',
        accepted: true,
        last: false,
        nextSequence: 1,
        audioBytes: 44,
        audioBlake3: 'hash',
        closed: false,
        events: [
          {
            type: 'userTurn',
            turnIndex: 0,
            source: 'webRtcBridge',
            transcript: 'hello',
            correctedTranscript: 'hello',
            commandText: 'hello',
            audioBytes: 44,
            audioBlake3: 'hash',
            sampleRateHz: 16000,
            userRequestedEnd: false,
            artifactIds: [],
          },
        ],
      },
      {
        callId: 'call-123',
        nextSequence: 1,
        completedTurns: 1,
        closed: false,
        terminalReason: null,
        idleTimeoutMs: 30000,
        maxDurationMs: 600000,
        idleElapsedMs: 50,
        durationElapsedMs: 100,
        events: [],
      },
      {
        callId: 'call-123',
        closed: true,
        nextSequence: 1,
        completedTurns: 1,
        terminalReason: 'clientClosed',
        events: [{ type: 'ended', reason: 'clientClosed', completedTurns: 1 }],
      },
    ];
    const fetchMock = vi.fn(async () => {
      const response = responses.shift();
      return new Response(JSON.stringify(response), {
        status: 200,
        headers: { 'Content-Type': 'application/json' },
      });
    });
    const client = new ApiClient({
      baseUrl: 'http://localhost:8080/api/v1',
      fetch: fetchMock as typeof fetch,
    });

    await expect(
      client.pushVoiceCallChunk('call/123', {
        audioBase64: 'UklGRg==',
        contentType: 'audio/wav',
        sequence: 0,
        last: false,
      }),
    ).resolves.toMatchObject({ accepted: true, nextSequence: 1 });
    await expect(client.reconnectVoiceCall('call/123')).resolves.toMatchObject({
      callId: 'call-123',
      durationElapsedMs: 100,
    });
    await expect(client.finalizeVoiceCall('call/123')).resolves.toMatchObject({
      closed: true,
      terminalReason: 'clientClosed',
    });

    expect(fetchMock).toHaveBeenNthCalledWith(
      1,
      'http://localhost:8080/api/v1/voice/calls/call%2F123/chunks',
      expect.objectContaining({
        method: 'POST',
        headers: expect.objectContaining({
          'Content-Type': 'application/json',
        }),
        body: JSON.stringify({
          audioBase64: 'UklGRg==',
          contentType: 'audio/wav',
          sequence: 0,
          last: false,
        }),
      }),
    );
    expect(fetchMock).toHaveBeenNthCalledWith(
      2,
      'http://localhost:8080/api/v1/voice/calls/call%2F123/reconnect',
      expect.objectContaining({ method: 'POST' }),
    );
    expect(fetchMock).toHaveBeenNthCalledWith(
      3,
      'http://localhost:8080/api/v1/voice/calls/call%2F123',
      expect.objectContaining({ method: 'DELETE' }),
    );
  });
});
