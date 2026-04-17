/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * ACP LLM Adapter — wraps a cloud LLM as a minimal ACP server over stdio.
 *
 * Reads JSON-RPC requests from stdin (line-delimited) and forwards
 * prompts to the cloud LLM via the browser-backend HTTP proxy.
 * Supports initialize, session/new, and session/prompt methods.
 */

import { createInterface } from 'node:readline';
import { randomUUID } from 'node:crypto';

interface AcpLlmAdapterConfig {
  /** LLM endpoint (browser-backend proxy). Default: http://localhost:18081 */
  llmEndpoint?: string | undefined;
  /** Model name to use. Default: 'default' */
  model?: string | undefined;
}

// JSON-RPC 2.0 types
interface JsonRpcRequest {
  jsonrpc: '2.0';
  id?: string | number | null;
  method: string;
  params?: unknown;
}

interface JsonRpcResponse {
  jsonrpc: '2.0';
  id: string | number | null;
  result?: unknown;
  error?: { code: number; message: string; data?: unknown };
}

interface JsonRpcNotification {
  jsonrpc: '2.0';
  method: string;
  params?: unknown;
}

class AcpLlmAdapter {
  private config: Required<Pick<AcpLlmAdapterConfig, 'llmEndpoint' | 'model'>>;
  private sessions = new Map<string, { messages: Array<{ role: string; content: string }> }>();

  constructor(config?: AcpLlmAdapterConfig) {
    this.config = {
      llmEndpoint: config?.llmEndpoint ?? 'http://localhost:18081',
      model: config?.model ?? 'default',
    };
  }

  async start(): Promise<void> {
    const rl = createInterface({ input: process.stdin, terminal: false });

    for await (const line of rl) {
      const trimmed = line.trim();
      if (!trimmed) continue;

      try {
        const request = JSON.parse(trimmed) as JsonRpcRequest;
        await this.handleRequest(request);
      } catch {
        // Parse error
        this.sendResponse({
          jsonrpc: '2.0',
          id: null,
          error: { code: -32700, message: 'Parse error' },
        });
      }
    }
  }

  private async handleRequest(request: JsonRpcRequest): Promise<void> {
    const { id, method, params } = request;

    switch (method) {
      case 'initialize':
        this.sendResponse({
          jsonrpc: '2.0',
          id: id ?? null,
          result: {
            protocolVersion: 1,
            agentCapabilities: {
              streaming: true,
              _meta: {
                'agent.harbor': {
                  adapterType: 'cloud-llm',
                  chatOnly: true,
                },
              },
            },
          },
        });
        break;

      case 'session/new': {
        const sessionId = `sess-${randomUUID().slice(0, 8)}`;
        this.sessions.set(sessionId, { messages: [] });
        this.sendResponse({
          jsonrpc: '2.0',
          id: id ?? null,
          result: { sessionId },
        });
        break;
      }

      case 'session/prompt': {
        const p = params as Record<string, unknown> | undefined;
        const sessionId = (p?.['sessionId'] as string) ?? '';
        const content = extractPromptContent(p);

        const session = this.sessions.get(sessionId);
        if (!session) {
          this.sendResponse({
            jsonrpc: '2.0',
            id: id ?? null,
            error: { code: -32001, message: `Session ${sessionId} not found` },
          });
          return;
        }

        // Add user message to conversation
        session.messages.push({ role: 'user', content });

        // Send to LLM
        try {
          const response = await this.sendToLlm(session.messages);

          // Add assistant response to conversation history
          session.messages.push({ role: 'assistant', content: response });

          // Emit as session/update notification
          this.sendNotification({
            jsonrpc: '2.0',
            method: 'session/update',
            params: {
              sessionId,
              update: {
                sessionUpdate: 'agent_message_chunk',
                content: { type: 'text', text: response },
              },
            },
          });

          // Send prompt response
          this.sendResponse({
            jsonrpc: '2.0',
            id: id ?? null,
            result: {
              sessionId,
              stopReason: 'end_turn',
            },
          });
        } catch (err) {
          this.sendResponse({
            jsonrpc: '2.0',
            id: id ?? null,
            error: {
              code: -32002,
              message: `LLM request failed: ${err instanceof Error ? err.message : String(err)}`,
            },
          });
        }
        break;
      }

      default:
        if (id !== undefined && id !== null) {
          this.sendResponse({
            jsonrpc: '2.0',
            id,
            error: { code: -32601, message: `Method not found: ${method}` },
          });
        }
    }
  }

  private async sendToLlm(messages: Array<{ role: string; content: string }>): Promise<string> {
    const response = await fetch(`${this.config.llmEndpoint}/v1/chat/completions`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({
        model: this.config.model,
        messages,
        stream: false,
      }),
    });

    if (!response.ok) {
      const body = await response.text();
      throw new Error(`HTTP ${response.status}: ${body}`);
    }

    const json = (await response.json()) as { choices?: Array<{ message?: { content?: string } }> };
    return json.choices?.[0]?.message?.content ?? '';
  }

  private sendResponse(response: JsonRpcResponse): void {
    process.stdout.write(JSON.stringify(response) + '\n');
  }

  private sendNotification(notification: JsonRpcNotification): void {
    process.stdout.write(JSON.stringify(notification) + '\n');
  }
}

function extractPromptContent(params: Record<string, unknown> | undefined): string {
  if (!params) return '';
  // ACP prompt can have content as string or content blocks
  const content = params['content'];
  if (typeof content === 'string') return content;
  if (Array.isArray(content)) {
    return content
      .filter(
        (b: unknown): b is Record<string, unknown> =>
          typeof b === 'object' && b !== null && (b as Record<string, unknown>)['type'] === 'text',
      )
      .map(b => (b as Record<string, unknown>)['text'] as string)
      .join('\n');
  }
  // Try message field
  const message = params['message'];
  if (typeof message === 'string') return message;
  return '';
}

export { AcpLlmAdapter, type AcpLlmAdapterConfig };
