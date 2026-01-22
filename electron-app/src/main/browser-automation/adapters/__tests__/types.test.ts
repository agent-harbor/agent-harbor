/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Unit tests for chat adapter types.
 * Tests JSON serialization/deserialization of types containing Date and Set.
 */

import { test, expect } from '@playwright/test';
import {
  ChatFeature,
  MessageRole,
  type ModelInfo,
  modelInfoToJson,
  modelInfoFromJson,
  type ChatMessage,
  chatMessageToJson,
  chatMessageFromJson,
  type ChatStreamEvent,
  chatStreamEventToJson,
  chatStreamEventFromJson,
  type ChatSummary,
  chatSummaryToJson,
  chatSummaryFromJson,
} from '../types.js';

test.describe('ChatFeature enum', () => {
  test('should have all expected values', () => {
    // Verify all response mode features
    expect(ChatFeature.ExtendedThinking).toBe('extended_thinking');
    expect(ChatFeature.DeepResearch).toBe('deep_research');
    expect(ChatFeature.AgentMode).toBe('agent_mode');
    expect(ChatFeature.WebSearch).toBe('web_search');
    expect(ChatFeature.CodeExecution).toBe('code_execution');

    // Verify content type features
    expect(ChatFeature.ImageGeneration).toBe('image_generation');
    expect(ChatFeature.VideoGeneration).toBe('video_generation');
    expect(ChatFeature.FileUpload).toBe('file_upload');
    expect(ChatFeature.VoiceInput).toBe('voice_input');

    // Verify UI features
    expect(ChatFeature.Artifacts).toBe('artifacts');
    expect(ChatFeature.Canvas).toBe('canvas');
    expect(ChatFeature.ModelSelection).toBe('model_selection');

    // Verify integration features
    expect(ChatFeature.McpIntegration).toBe('mcp_integration');
    expect(ChatFeature.ExternalIntegrations).toBe('external_integrations');

    // Verify history features
    expect(ChatFeature.ChatHistory).toBe('chat_history');
    expect(ChatFeature.ChatExport).toBe('chat_export');
    expect(ChatFeature.ChatSharing).toBe('chat_sharing');
  });

  test('should be usable in Sets', () => {
    const features = new Set<ChatFeature>([ChatFeature.ExtendedThinking, ChatFeature.WebSearch]);

    expect(features.has(ChatFeature.ExtendedThinking)).toBe(true);
    expect(features.has(ChatFeature.WebSearch)).toBe(true);
    expect(features.has(ChatFeature.DeepResearch)).toBe(false);
    expect(features.size).toBe(2);
  });
});

test.describe('MessageRole enum', () => {
  test('should have correct values', () => {
    expect(MessageRole.User).toBe('user');
    expect(MessageRole.Assistant).toBe('assistant');
    expect(MessageRole.System).toBe('system');
  });
});

test.describe('ModelInfo serialization', () => {
  test('should convert ModelInfo to JSON and back', () => {
    const modelInfo: ModelInfo = {
      id: 'gpt-4o',
      displayName: 'GPT-4o',
      description: 'Most advanced model',
      modelFeatures: new Set([
        ChatFeature.ExtendedThinking,
        ChatFeature.WebSearch,
        ChatFeature.ImageGeneration,
      ]),
      requiresPaid: true,
    };

    // Convert to JSON
    const json = modelInfoToJson(modelInfo);

    expect(json.id).toBe('gpt-4o');
    expect(json.displayName).toBe('GPT-4o');
    expect(json.description).toBe('Most advanced model');
    expect(json.requiresPaid).toBe(true);
    expect(Array.isArray(json.modelFeatures)).toBe(true);
    expect(json.modelFeatures).toContain(ChatFeature.ExtendedThinking);
    expect(json.modelFeatures).toContain(ChatFeature.WebSearch);
    expect(json.modelFeatures).toContain(ChatFeature.ImageGeneration);
    expect(json.modelFeatures.length).toBe(3);

    // Verify JSON is serializable
    const jsonString = JSON.stringify(json);
    expect(typeof jsonString).toBe('string');

    // Convert back from JSON
    const parsed = JSON.parse(jsonString);
    const restored = modelInfoFromJson(parsed);

    expect(restored.id).toBe(modelInfo.id);
    expect(restored.displayName).toBe(modelInfo.displayName);
    expect(restored.description).toBe(modelInfo.description);
    expect(restored.requiresPaid).toBe(modelInfo.requiresPaid);
    expect(restored.modelFeatures instanceof Set).toBe(true);
    expect(restored.modelFeatures.has(ChatFeature.ExtendedThinking)).toBe(true);
    expect(restored.modelFeatures.has(ChatFeature.WebSearch)).toBe(true);
    expect(restored.modelFeatures.has(ChatFeature.ImageGeneration)).toBe(true);
    expect(restored.modelFeatures.size).toBe(3);
  });

  test('should handle ModelInfo without optional fields', () => {
    const modelInfo: ModelInfo = {
      id: 'test-model',
      displayName: 'Test Model',
      modelFeatures: new Set(),
      requiresPaid: false,
    };

    const json = modelInfoToJson(modelInfo);
    expect(json.description).toBeUndefined();
    expect(json.modelFeatures.length).toBe(0);

    const restored = modelInfoFromJson(json);
    expect(restored.description).toBeUndefined();
    expect(restored.modelFeatures.size).toBe(0);
  });
});

test.describe('ChatMessage serialization', () => {
  test('should convert ChatMessage to JSON and back', () => {
    const timestamp = new Date('2025-01-22T12:00:00Z');
    const message: ChatMessage = {
      role: MessageRole.Assistant,
      content: 'Hello, how can I help you?',
      id: 'msg-123',
      timestamp,
      artifacts: [
        {
          id: 'artifact-1',
          artifactType: { type: 'code', language: 'typescript' },
          title: 'Sample Code',
          content: 'console.log("hello");',
        },
      ],
      citations: [
        {
          index: 1,
          url: 'https://example.com',
          title: 'Example',
          snippet: 'Example text',
        },
      ],
    };

    // Convert to JSON
    const json = chatMessageToJson(message);

    expect(json.role).toBe(MessageRole.Assistant);
    expect(json.content).toBe('Hello, how can I help you?');
    expect(json.id).toBe('msg-123');
    expect(json.timestamp).toBe('2025-01-22T12:00:00.000Z');
    expect(json.artifacts?.[0].id).toBe('artifact-1');
    expect(json.citations?.[0].url).toBe('https://example.com');

    // Verify JSON is serializable
    const jsonString = JSON.stringify(json);
    expect(typeof jsonString).toBe('string');

    // Convert back from JSON
    const parsed = JSON.parse(jsonString);
    const restored = chatMessageFromJson(parsed);

    expect(restored.role).toBe(message.role);
    expect(restored.content).toBe(message.content);
    expect(restored.id).toBe(message.id);
    expect(restored.timestamp instanceof Date).toBe(true);
    expect(restored.timestamp?.toISOString()).toBe(timestamp.toISOString());
    expect(restored.artifacts?.[0].id).toBe('artifact-1');
    expect(restored.citations?.[0].url).toBe('https://example.com');
  });

  test('should handle ChatMessage without optional fields', () => {
    const message: ChatMessage = {
      role: MessageRole.User,
      content: 'Simple message',
    };

    const json = chatMessageToJson(message);
    expect(json.id).toBeUndefined();
    expect(json.timestamp).toBeUndefined();
    expect(json.artifacts).toBeUndefined();
    expect(json.citations).toBeUndefined();

    const restored = chatMessageFromJson(json);
    expect(restored.id).toBeUndefined();
    expect(restored.timestamp).toBeUndefined();
    expect(restored.artifacts).toBeUndefined();
    expect(restored.citations).toBeUndefined();
  });
});

test.describe('ChatStreamEvent serialization', () => {
  test('should convert started event to JSON and back', () => {
    const timestamp = new Date('2025-01-22T12:00:00Z');
    const event: ChatStreamEvent = {
      event: 'started',
      messageId: 'msg-123',
      model: 'gpt-4o',
      timestamp,
    };

    // Convert to JSON
    const json = chatStreamEventToJson(event);
    expect(json.event).toBe('started');
    if (json.event === 'started') {
      expect(json.timestamp).toBe('2025-01-22T12:00:00.000Z');
      expect(json.messageId).toBe('msg-123');
      expect(json.model).toBe('gpt-4o');
    }

    // Verify JSON is serializable
    const jsonString = JSON.stringify(json);
    expect(typeof jsonString).toBe('string');

    // Convert back from JSON
    const parsed = JSON.parse(jsonString);
    const restored = chatStreamEventFromJson(parsed);

    expect(restored.event).toBe('started');
    if (restored.event === 'started') {
      expect(restored.timestamp instanceof Date).toBe(true);
      expect(restored.timestamp.toISOString()).toBe(timestamp.toISOString());
      expect(restored.messageId).toBe('msg-123');
      expect(restored.model).toBe('gpt-4o');
    }
  });

  test('should pass through non-started events unchanged', () => {
    const textEvent: ChatStreamEvent = {
      event: 'text_delta',
      content: 'Hello',
    };

    const json = chatStreamEventToJson(textEvent);
    expect(json.event).toBe('text_delta');
    if (json.event === 'text_delta') {
      expect(json.content).toBe('Hello');
    }

    const restored = chatStreamEventFromJson(json);
    expect(restored.event).toBe('text_delta');
    if (restored.event === 'text_delta') {
      expect(restored.content).toBe('Hello');
    }
  });

  test('should handle completed event', () => {
    const event: ChatStreamEvent = {
      event: 'completed',
      messageId: 'msg-456',
      usage: {
        inputTokens: 100,
        outputTokens: 200,
        thinkingTokens: 50,
      },
      durationMs: 1500,
    };

    const json = chatStreamEventToJson(event);
    expect(json.event).toBe('completed');

    const restored = chatStreamEventFromJson(json);
    expect(restored.event).toBe('completed');
    if (restored.event === 'completed') {
      expect(restored.usage?.inputTokens).toBe(100);
      expect(restored.usage?.outputTokens).toBe(200);
      expect(restored.durationMs).toBe(1500);
    }
  });

  test('should handle failed event', () => {
    const event: ChatStreamEvent = {
      event: 'failed',
      error: 'Rate limit exceeded',
      errorCode: 'RATE_LIMIT',
      recoverable: true,
    };

    const json = chatStreamEventToJson(event);
    const restored = chatStreamEventFromJson(json);

    expect(restored.event).toBe('failed');
    if (restored.event === 'failed') {
      expect(restored.error).toBe('Rate limit exceeded');
      expect(restored.errorCode).toBe('RATE_LIMIT');
      expect(restored.recoverable).toBe(true);
    }
  });

  test('should handle thinking events', () => {
    const thinkingDelta: ChatStreamEvent = {
      event: 'thinking_delta',
      content: 'Let me think about this...',
      summarized: false,
    };

    const thinkingComplete: ChatStreamEvent = {
      event: 'thinking_complete',
      tokenCount: 500,
      durationMs: 3000,
    };

    const deltJson = chatStreamEventToJson(thinkingDelta);
    const completeJson = chatStreamEventToJson(thinkingComplete);

    const restoredDelta = chatStreamEventFromJson(deltJson);
    const restoredComplete = chatStreamEventFromJson(completeJson);

    expect(restoredDelta.event).toBe('thinking_delta');
    expect(restoredComplete.event).toBe('thinking_complete');
  });

  test('should handle artifact events', () => {
    const startEvent: ChatStreamEvent = {
      event: 'artifact_start',
      artifactId: 'art-123',
      artifactType: { type: 'code', language: 'python' },
      title: 'Hello World Script',
    };

    const deltaEvent: ChatStreamEvent = {
      event: 'artifact_delta',
      artifactId: 'art-123',
      content: 'print("hello")',
    };

    const endEvent: ChatStreamEvent = {
      event: 'artifact_end',
      artifactId: 'art-123',
    };

    // All should pass through unchanged
    expect(chatStreamEventFromJson(chatStreamEventToJson(startEvent))).toEqual(startEvent);
    expect(chatStreamEventFromJson(chatStreamEventToJson(deltaEvent))).toEqual(deltaEvent);
    expect(chatStreamEventFromJson(chatStreamEventToJson(endEvent))).toEqual(endEvent);
  });

  test('should handle research events', () => {
    const planEvent: ChatStreamEvent = {
      event: 'research_plan_created',
      steps: [
        { index: 0, description: 'Search for basics', query: 'intro to topic' },
        { index: 1, description: 'Deep dive', query: 'advanced topic' },
      ],
      estimatedDurationMs: 60000,
    };

    const stepEvent: ChatStreamEvent = {
      event: 'research_step_update',
      stepIndex: 0,
      status: 'in_progress',
      detail: 'Searching...',
    };

    const sourceEvent: ChatStreamEvent = {
      event: 'research_source',
      url: 'https://example.com/article',
      title: 'Useful Article',
      snippet: 'This article explains...',
      relevance: 0.95,
    };

    expect(chatStreamEventFromJson(chatStreamEventToJson(planEvent))).toEqual(planEvent);
    expect(chatStreamEventFromJson(chatStreamEventToJson(stepEvent))).toEqual(stepEvent);
    expect(chatStreamEventFromJson(chatStreamEventToJson(sourceEvent))).toEqual(sourceEvent);
  });

  test('should handle code block events', () => {
    const startEvent: ChatStreamEvent = {
      event: 'code_block_start',
      language: 'javascript',
      filename: 'app.js',
    };

    const deltaEvent: ChatStreamEvent = {
      event: 'code_delta',
      content: 'const x = 1;',
    };

    const endEvent: ChatStreamEvent = {
      event: 'code_block_end',
    };

    expect(chatStreamEventFromJson(chatStreamEventToJson(startEvent))).toEqual(startEvent);
    expect(chatStreamEventFromJson(chatStreamEventToJson(deltaEvent))).toEqual(deltaEvent);
    expect(chatStreamEventFromJson(chatStreamEventToJson(endEvent))).toEqual(endEvent);
  });

  test('should handle tool call events', () => {
    const startEvent: ChatStreamEvent = {
      event: 'tool_call_start',
      toolId: 'tool-123',
      toolName: 'web_search',
      arguments: { query: 'test query' },
    };

    const endEvent: ChatStreamEvent = {
      event: 'tool_call_end',
      toolId: 'tool-123',
      result: { results: ['result1', 'result2'] },
      success: true,
    };

    expect(chatStreamEventFromJson(chatStreamEventToJson(startEvent))).toEqual(startEvent);
    expect(chatStreamEventFromJson(chatStreamEventToJson(endEvent))).toEqual(endEvent);
  });

  test('should handle image events', () => {
    const startEvent: ChatStreamEvent = {
      event: 'image_generation_start',
      prompt: 'A sunset over mountains',
      count: 2,
    };

    const generatedEvent: ChatStreamEvent = {
      event: 'image_generated',
      url: 'https://example.com/image.png',
      index: 0,
      revisedPrompt: 'A beautiful sunset over mountains with warm colors',
    };

    expect(chatStreamEventFromJson(chatStreamEventToJson(startEvent))).toEqual(startEvent);
    expect(chatStreamEventFromJson(chatStreamEventToJson(generatedEvent))).toEqual(generatedEvent);
  });

  test('should handle citation event', () => {
    const event: ChatStreamEvent = {
      event: 'citation',
      index: 1,
      url: 'https://example.com/source',
      title: 'Source Title',
      snippet: 'Relevant text...',
    };

    expect(chatStreamEventFromJson(chatStreamEventToJson(event))).toEqual(event);
  });
});

test.describe('ChatSummary serialization', () => {
  test('should convert ChatSummary to JSON and back', () => {
    const createdAt = new Date('2025-01-20T10:00:00Z');
    const updatedAt = new Date('2025-01-22T15:30:00Z');
    const summary: ChatSummary = {
      id: 'chat-123',
      title: 'Discussion about TypeScript',
      preview: 'Let me explain how generics work...',
      createdAt,
      updatedAt,
      messageCount: 42,
      model: 'gpt-4o',
      url: 'https://chat.openai.com/c/chat-123',
    };

    // Convert to JSON
    const json = chatSummaryToJson(summary);

    expect(json.id).toBe('chat-123');
    expect(json.title).toBe('Discussion about TypeScript');
    expect(json.createdAt).toBe('2025-01-20T10:00:00.000Z');
    expect(json.updatedAt).toBe('2025-01-22T15:30:00.000Z');
    expect(json.messageCount).toBe(42);

    // Verify JSON is serializable
    const jsonString = JSON.stringify(json);
    expect(typeof jsonString).toBe('string');

    // Convert back from JSON
    const parsed = JSON.parse(jsonString);
    const restored = chatSummaryFromJson(parsed);

    expect(restored.id).toBe(summary.id);
    expect(restored.title).toBe(summary.title);
    expect(restored.createdAt instanceof Date).toBe(true);
    expect(restored.createdAt?.toISOString()).toBe(createdAt.toISOString());
    expect(restored.updatedAt instanceof Date).toBe(true);
    expect(restored.updatedAt?.toISOString()).toBe(updatedAt.toISOString());
    expect(restored.messageCount).toBe(42);
    expect(restored.model).toBe('gpt-4o');
    expect(restored.url).toBe('https://chat.openai.com/c/chat-123');
  });

  test('should handle ChatSummary without optional fields', () => {
    const summary: ChatSummary = {
      id: 'chat-456',
    };

    const json = chatSummaryToJson(summary);
    expect(json.title).toBeUndefined();
    expect(json.preview).toBeUndefined();
    expect(json.createdAt).toBeUndefined();
    expect(json.updatedAt).toBeUndefined();
    expect(json.messageCount).toBeUndefined();
    expect(json.model).toBeUndefined();
    expect(json.url).toBeUndefined();

    const restored = chatSummaryFromJson(json);
    expect(restored.id).toBe('chat-456');
    expect(restored.title).toBeUndefined();
    expect(restored.createdAt).toBeUndefined();
    expect(restored.updatedAt).toBeUndefined();
  });
});
